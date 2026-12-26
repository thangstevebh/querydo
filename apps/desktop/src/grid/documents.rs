//! Cells of documents. A cell shows what its document has with the changes made; its editor says
//! the kind of the value beside the text, and stays open over a text that is no value of that kind.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::table::TableState;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::*;
use qd_core::{
    DocumentBytes, DocumentChange, DocumentStep, DocumentValue, NoDocumentEdit, Row,
    TextProblemKind, Value, ValueProblem,
};
use qd_engine::{DocumentRow, ResultBuffer, SavedDocument};
use rust_i18n::t;

use super::tree::Wrong;
use super::{Editing, Field, ResultGrid, Spot};
use crate::documents_tab::sentences;
use crate::edit::documents::EditedDocument;
use crate::edit::{self, Applied, Editability, Pending, Refusal, Tally, is_added};
use crate::theme::{TEXT_SM, TEXT_XS, code_font, color, tokens};
use crate::ui;
use crate::ui::menu::{Menu, MenuItem, MenuState};

/// Where `⌥↓` opens the kinds of the value being typed.
pub const KIND_CONTEXT: &str = "DocumentValue";

const KINDS_WIDTH: f32 = 250.;
/// Why the text is refused, under the cell.
const PROBLEM_WIDTH: Pixels = px(330.);
/// The icons of the kind, smaller than the 14 of other icons.
const KIND_ICON: f32 = 12.;

/// The fewest and the most characters of a text the editor of a cell makes room for.
const ROOM: (usize, usize) = (12, 32);
/// The frame and the arrow of the kind, in characters.
const KIND_CHARS: usize = 4;

/// What the value being typed is, beside its text.
pub(super) struct Typed {
    /// By the server's name.
    pub kind: &'static str,
    /// Why the text is no such value. In the cell it is said once the text was to be kept, in the
    /// large editor while it is typed.
    pub problem: Option<SharedString>,
    /// The kinds to choose from, open.
    pub menu: Option<Entity<MenuState>>,
    /// The width of the editor, over the cells beside it: the kind would leave too little of a
    /// narrow column for the text.
    pub room: Option<Pixels>,
}

impl Typed {
    /// `drawn`: how wide the column is.
    pub fn with_room(mut self, text: &str, drawn: Option<Pixels>, cx: &App) -> Self {
        let chars = text.chars().count().clamp(ROOM.0, ROOM.1);
        let room = super::width(chars + self.kind.len() + KIND_CHARS, cx);
        self.room = drawn.filter(|drawn| *drawn < room).map(|_| room);
        self
    }
}

/// The cells of a row as its document has them.
impl ResultGrid {
    /// What shows the document of `row`, and its row there: with the changes made, it is alone in
    /// a buffer of its own.
    pub fn document_of(&self, row: usize) -> Option<(Arc<ResultBuffer>, usize)> {
        match self.document_apart(row) {
            Some(alone) => Some((Arc::clone(alone), 0)),
            None => self.read_of(row),
        }
    }

    /// The same without what is typed in it: as it was read, stored by a save, or made for a new
    /// row.
    pub fn read_of(&self, row: usize) -> Option<(Arc<ResultBuffer>, usize)> {
        match is_added(row) {
            true => Some((Arc::clone(self.edit.added_document(row)?), 0)),
            false => Some((Arc::clone(self.buffer.as_ref()?), row)),
        }
    }

    /// An edited document, its changes made, or an added one: what the buffer of the grid does not
    /// have.
    pub fn document_apart(&self, row: usize) -> Option<&Arc<ResultBuffer>> {
        let edited = self.edit.document(row).map(|edited| &edited.shown);
        edited.or_else(|| self.edit.added_document(row))
    }

    pub(super) fn is_apart(&self, row: usize) -> bool {
        self.document_apart(row).is_some()
    }

    /// The cells of such a document.
    pub(super) fn row_apart(&self, row: usize) -> Option<Row> {
        self.document_apart(row)?.rows(0..1).get(0).cloned()
    }

    /// The value at `at` is the id made for a new document: it shows as left out.
    pub fn is_made_id(&self, row: usize, at: &[DocumentStep]) -> bool {
        self.document_apart(row)
            .is_some_and(|alone| alone.is_made_id(at))
    }

    pub fn is_made_id_at(&self, row: usize, col: usize) -> bool {
        // Asked of each cell drawn, and few rows are new.
        self.edit.is_new(row) && self.place(col).is_some_and(|at| self.is_made_id(row, &at))
    }

    /// A document for a new row, alone in its buffer: a copy of what `from` shows, or an empty one.
    /// `None` where the rows are no documents.
    pub(super) fn new_document(
        &self,
        from: Option<usize>,
    ) -> Option<Result<Arc<ResultBuffer>, Refusal>> {
        self.edit.target_document()?;
        let from = from.and_then(|row| {
            let (buffer, row) = self.document_of(row)?;
            buffer.document(row)
        });
        let made = self.buffer.as_ref()?.new_document(from)?;
        let refusal = |why: NoDocumentEdit| Refusal::Cell(why.to_string().into());
        Some(made.map(Arc::new).map_err(refusal))
    }

    /// The key a column shows; `None` for the column of the keys without one of their own.
    pub fn path(&self, col: usize) -> Option<&[String]> {
        let column = self.buffer.as_ref()?.document_columns().get(col)?;
        column.path.as_deref()
    }

    fn place(&self, col: usize) -> Option<Vec<DocumentStep>> {
        let keys = self.path(col)?.iter();
        Some(keys.map(|key| DocumentStep::Key(key.clone())).collect())
    }

    /// The column that shows the value at `at`, or what is nearest around it.
    fn col_of(&self, at: &[DocumentStep]) -> Option<usize> {
        let buffer = self.buffer.as_ref()?;
        let columns = buffer.document_columns().iter().enumerate();
        let around = columns.filter_map(|(col, column)| {
            let path = column.path.as_ref()?;
            let steps = at.iter().take(path.len());
            let same = steps
                .zip(path)
                .all(|(step, key)| matches!(step, DocumentStep::Key(step) if step == key));
            (path.len() <= at.len() && same).then_some((path.len(), col))
        });
        around.max_by_key(|(len, _)| *len).map(|(_, col)| col)
    }

    /// Whether the cell at `row` and `col` can take an edit.
    pub fn may_edit(&self, row: usize, col: usize) -> Result<(), Refusal> {
        if self.edit.target_document().is_none() {
            return self.edit.check_cell(row, col, &self.columns);
        }
        let Some(at) = self.place(col) else {
            let name = self.column_name(col);
            let why = t!("documents.several_keys", column = name);
            return Err(Refusal::Cell(why.into()));
        };
        self.may_edit_at(row, &at)
    }

    /// Whether the value at `at` of the document can be another one, or a key come there.
    pub fn may_edit_at(&self, row: usize, at: &[DocumentStep]) -> Result<(), Refusal> {
        match self.edit.state {
            Editability::Documents(_) => {}
            Editability::Checking => return Err(Refusal::Checking),
            Editability::No(_) | Editability::Yes(_) => return Err(Refusal::Result),
        }
        if self.edit.is_deleted(row) {
            return Err(Refusal::Cell(t!("edit.deleted_row").into()));
        }
        let document = self.document_of(row);
        match document.and_then(|(buffer, row)| buffer.may_edit(row, at)) {
            Some(Ok(())) => Ok(()),
            Some(Err(why)) => Err(Refusal::Cell(why.to_string().into())),
            None => Err(Refusal::Checking),
        }
    }

    /// The text an editor of the cell starts with, and its kind: for a cell without a value, the
    /// kind most values of the column have.
    pub(super) fn typed_text(&self, row: usize, col: usize) -> Option<(String, Typed)> {
        let at = self.place(col)?;
        let value = self.shown_value(row, col);
        self.typed_at(row, &at, value.is_none_or(|value| value == Value::Null))
    }

    /// The same for the value at `at` of the document. `empty`: it is NULL, left out, or not there.
    pub(super) fn typed_at(
        &self,
        row: usize,
        at: &[DocumentStep],
        empty: bool,
    ) -> Option<(String, Typed)> {
        let (buffer, in_buffer) = self.document_of(row)?;
        let held = buffer.edited_text(in_buffer, at).filter(|_| !empty);
        let (text, kind) = match held {
            Some(held) => (held.text, held.kind),
            None => (String::new(), self.usual_kind(at)?),
        };
        let typed = Typed {
            kind,
            problem: None,
            menu: None,
            room: None,
        };
        Some((text, typed))
    }

    /// The kind most of the documents loaded have at `at`, else the first one of the list. A place
    /// in an array is that of one document only.
    pub(super) fn usual_kind(&self, at: &[DocumentStep]) -> Option<&'static str> {
        let keys = at.iter().map(|step| match step {
            DocumentStep::Key(key) => Some(key.clone()),
            DocumentStep::Item(_) => None,
        });
        let keys: Option<Vec<String>> = keys.collect();
        let usual = keys.and_then(|keys| self.buffer.as_ref()?.usual_kind(&keys));
        let kinds = self.edit.target_document()?.texts.kinds();
        usual.or_else(|| kinds.first().map(|kind| kind.name))
    }

    /// The value the editor holds, or why it holds none.
    pub(super) fn read_typed(
        &self,
        editing: &Editing,
        cx: &App,
    ) -> Result<DocumentValue, SharedString> {
        let target = self.edit.target_document();
        let (Some(typed), Some(target)) = (&editing.typed, target) else {
            return Err(SharedString::default());
        };
        let text = editing.text(cx);
        let read = target.texts.read_value(&text, typed.kind);
        read.map_err(|problem| said(&problem, &text))
    }

    /// Puts what the editor holds into its document, or says why it can't.
    pub(super) fn keep_typed(&mut self, editing: &Editing, cx: &App) -> Result<(), Wrong> {
        let (at, value) = self.read_editing(editing, cx)?;
        self.change_at(editing.row, at.clone(), Some(value))?;
        if editing.spot.is_new() {
            self.new_key = Some(at);
        }
        Ok(())
    }

    /// Where the value the editor holds goes, and the value.
    pub(super) fn read_editing(
        &self,
        editing: &Editing,
        cx: &App,
    ) -> Result<(Vec<DocumentStep>, DocumentValue), Wrong> {
        let at = match &editing.spot {
            Spot::Cell(col) => self.place(*col).unwrap_or_default(),
            Spot::Tree(spot) => self.place_in(editing.row, spot, cx)?,
        };
        Ok((at, self.read_typed(editing, cx)?))
    }

    /// Puts `to` at the place; `None` takes its key out of the document.
    pub(super) fn change_at(
        &mut self,
        row: usize,
        at: Vec<DocumentStep>,
        to: Option<DocumentValue>,
    ) -> Result<(), SharedString> {
        let Some((read, in_read)) = self.read_of(row) else {
            return Ok(());
        };
        let change = DocumentChange { at: at.clone(), to };
        match read.with_change(in_read, self.changes(row), change) {
            Some(Ok(changes)) => self.set_changes((&read, in_read), row, at, changes),
            Some(Err(why)) => return Err(why.to_string().into()),
            None => {}
        }
        Ok(())
    }

    fn changes(&self, row: usize) -> &[DocumentChange] {
        let edited = self.edit.document(row);
        edited.map_or(&[], |edited| &edited.changes)
    }

    fn set_changes(
        &mut self,
        (read, in_read): (&ResultBuffer, usize),
        row: usize,
        at: Vec<DocumentStep>,
        changes: Vec<DocumentChange>,
    ) {
        let edited = EditedDocument::new(read, in_read, changes);
        self.edit.set_document(row, at, edited);
    }

    /// Revert Cell: the value at the cell's key, and those inside it, as they were read.
    pub(super) fn revert_document(&mut self, row: usize, col: usize) {
        if let Some(at) = self.place(col) {
            self.revert_place(row, at);
        }
    }

    pub(super) fn revert_place(&mut self, row: usize, at: Vec<DocumentStep>) {
        let Some((read, in_read)) = self.read_of(row) else {
            return;
        };
        if let Some(Ok(changes)) = read.without_change(in_read, self.changes(row), &at) {
            self.set_changes((&read, in_read), row, at, changes);
        }
    }

    /// `⌘Z`: the cell whose last change went back.
    pub(super) fn undo_document(&mut self) -> Option<(usize, usize)> {
        let (row, at, before) = self.edit.undo_document()?;
        let (read, in_read) = self.read_of(row)?;
        self.edit
            .put_document(row, EditedDocument::new(&read, in_read, before));
        Some((row, self.col_of(&at)?))
    }

    /// Remove Key: the document no longer has the key, which is not the same as NULL.
    pub fn remove_key(
        table: &mut TableState<Self>,
        row: usize,
        col: usize,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<(), Refusal> {
        Self::put(table, row, col, None, cx)
    }

    /// Set to NULL, or Remove Key for `None`, in place of what is typed in the cell.
    pub(super) fn put(
        table: &mut TableState<Self>,
        row: usize,
        col: usize,
        to: Option<DocumentValue>,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<(), Refusal> {
        if let Err(refusal) = table.delegate().may_edit(row, col) {
            table.delegate_mut().refused(&refusal);
            cx.notify();
            return Err(refusal);
        }
        Self::drop_editor(table, row, col, cx);
        let grid = table.delegate_mut();
        let at = grid.place(col).unwrap_or_default();
        grid.put_place(row, at, to, cx)
    }

    pub(super) fn put_place(
        &mut self,
        row: usize,
        at: Vec<DocumentStep>,
        to: Option<DocumentValue>,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<(), Refusal> {
        let changed = self.change_at(row, at, to).map_err(Refusal::Cell);
        if let Err(refusal) = &changed {
            self.refused(refusal);
        }
        cx.notify();
        changed
    }
}

/// The kind beside the text.
impl ResultGrid {
    /// The editor takes the keys again: its text can't be kept, and nothing else goes on before it
    /// is another or dropped.
    pub(super) fn hold_editor(
        table: &mut TableState<Self>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if let Some(cell) = table.delegate().editing_cell() {
            Self::reveal(table, cell, cx);
        }
        if let Some(name) = table.delegate_mut().held_in_tree() {
            name.update(cx, |name, cx| name.focus(window, cx));
            return cx.notify();
        }
        let field = table.delegate().editing.as_ref().map(|it| &it.field);
        match field {
            Some(Field::Line(input)) => {
                let input = input.clone();
                input.update(cx, |input, cx| input.focus(window, cx));
            }
            Some(Field::Area(area)) => {
                let area = area.clone();
                area.update(cx, |area, cx| area.focus(window, cx));
            }
            None => {}
        }
    }

    /// Why the text of the cell being edited can't be kept, once it was to be.
    pub fn unkept(&self) -> Option<&SharedString> {
        let typed = self.editing.as_ref()?.typed.as_ref()?;
        typed.problem.as_ref()
    }

    /// The kinds are open: the editor lost the keys to them, and gets them back.
    pub(super) fn choosing(&self) -> bool {
        let typed = self.editing.as_ref().and_then(|it| it.typed.as_ref());
        typed.is_some_and(|typed| typed.menu.is_some())
    }

    /// After the text or its kind changed: a problem once said follows them.
    pub(super) fn check_typed(&mut self, cx: &App) {
        let Some(editing) = &self.editing else {
            return;
        };
        let live = matches!(editing.field, Field::Area(_));
        let said = editing.typed.as_ref().map(|it| it.problem.is_some());
        let Some(true) = said.map(|said| said || live) else {
            return;
        };
        let wrong = match editing.touched {
            true => self.read_editing(editing, cx).err(),
            false => None,
        };
        if let Some(editing) = &mut self.editing {
            editing.say(wrong);
        }
    }

    pub fn open_kinds(
        table: &mut TableState<Self>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        let kinds = grid.edit.target_document().map(|it| it.texts.kinds());
        let typed = grid.editing.as_mut().and_then(|it| it.typed.as_mut());
        let (Some(kinds), Some(typed)) = (kinds, typed) else {
            return;
        };
        if typed.menu.is_none() {
            typed.menu = Some(ui::menu::open(
                kinds.len(),
                Some(current(kinds, typed.kind)),
                window,
                cx,
            ));
            cx.notify();
        }
    }

    fn close_kinds(
        table: &mut TableState<Self>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let editing = table.delegate_mut().editing.as_mut();
        let typed = editing.and_then(|editing| editing.typed.as_mut());
        if let Some(menu) = typed.and_then(|typed| typed.menu.take()) {
            ui::menu::restore_focus(&menu, window, cx);
            cx.notify();
        }
    }

    /// Another kind is a change, though the text stays as it is.
    fn choose_kind(
        table: &mut TableState<Self>,
        kind: &'static str,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        let Some(editing) = grid.editing.as_mut() else {
            return;
        };
        editing.spot.kind_chosen();
        if let Some(typed) = editing.typed.as_mut().filter(|it| it.kind != kind) {
            typed.kind = kind;
            editing.touched = true;
            grid.check_typed(cx);
        }
        cx.notify();
    }

    /// `decimal ▾`: the kind, and the menu that changes it under it.
    pub(super) fn kind_button(
        &self,
        typed: &Typed,
        cx: &mut Context<TableState<Self>>,
    ) -> AnyElement {
        let colors = tokens(cx);
        let open = typed.menu.as_ref();
        let menu = open.map(|menu| ui::menu::below(self.kinds_menu(menu, typed.kind, cx), true));
        let label = t!("documents.kind", kind = typed.kind);
        h_flex()
            .id("cell-kind")
            .test_support()
            .aria_label(SharedString::from(label))
            .relative()
            .flex_none()
            .occlude()
            .cursor_pointer()
            .gap(px(1.))
            .h(px(18.))
            .pl(px(5.))
            .pr(px(2.))
            .border_1()
            .border_color(color(match open {
                Some(_) => colors.accent,
                None => colors.line,
            }))
            .bg(color(colors.panel))
            .text_color(color(match open {
                Some(_) => colors.fg,
                None => colors.fg2,
            }))
            .font_family(code_font(cx))
            .text_size(px(TEXT_XS))
            .child(typed.kind)
            .child(Icon::new(IconName::ChevronDown).size(px(KIND_ICON)))
            .on_click(cx.listener(|table, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                Self::open_kinds(table, window, cx);
            }))
            .children(menu)
            .into_any_element()
    }

    fn kinds_menu(
        &self,
        menu: &Entity<MenuState>,
        kind: &str,
        cx: &mut Context<TableState<Self>>,
    ) -> Menu {
        let table = cx.entity();
        let close = {
            let table = table.clone();
            move |window: &mut Window, cx: &mut App| {
                table.update(cx, |table, cx| Self::close_kinds(table, window, cx));
            }
        };
        let target = self.edit.target_document();
        let kinds = target.map_or(&[][..], |target| target.texts.kinds());
        let at = current(kinds, kind);
        let items = kinds.iter().enumerate().map(|(ix, kind)| {
            let (table, name) = (table.clone(), kind.name);
            MenuItem::new(("kind", ix), name)
                .checked(ix == at)
                .trail(kind.note)
                .rule_before(ix + 1 == kinds.len())
                .on_choose(move |_, cx| {
                    table.update(cx, |table, cx| Self::choose_kind(table, name, cx));
                })
        });
        Menu::new("cell-kinds", menu, KINDS_WIDTH, close).items(items)
    }

    /// Why the text can't be kept, under its cell. The kinds take its place while they are open.
    pub(super) fn problem_box(typed: &Typed, text: &str, cx: &App) -> Option<AnyElement> {
        let problem = typed.problem.clone().filter(|_| typed.menu.is_none())?;
        let colors = tokens(cx);
        // The message starts with what was typed, unless it is long.
        let bold = (!text.is_empty() && problem.starts_with(text)).then(|| {
            let style = HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                ..HighlightStyle::default()
            };
            (0..text.len(), style)
        });
        let said = div()
            .id("cell-problem")
            .test_support()
            .aria_label(problem.clone())
            .w(PROBLEM_WIDTH)
            // The cells of the table keep theirs on one line.
            .whitespace_normal()
            .mt(px(2.))
            .py(px(5.))
            .px(px(8.))
            .bg(color(colors.bg))
            .border_1()
            .border_color(color(colors.line))
            .text_color(color(colors.fg))
            .text_size(px(TEXT_SM))
            .line_height(relative(1.45))
            .child(StyledText::new(problem).with_highlights(bold));
        let anchored = anchored().snap_to_window_with_margin(px(8.)).child(said);
        let under = div().absolute().left_0().top_full();
        Some(
            under
                .child(deferred(anchored).with_priority(1))
                .into_any_element(),
        )
    }

    /// The columns are others: the edited documents show in those too, and the cell being edited
    /// stays with its key. `from`: which column each was.
    pub(super) fn move_documents(&mut self, from: &[Option<usize>]) {
        if let Some(read) = self.buffer.clone() {
            self.edit.documents_in(&read);
        }
        if let Some(col) = self.editing.as_ref().and_then(Editing::col) {
            let now = from.iter().position(|from| *from == Some(col));
            self.editing = self.editing.take().zip(now).map(|(editing, col)| Editing {
                spot: Spot::Cell(col),
                ..editing
            });
        }
    }

    /// Something typed would be lost with the rows, be it a text that is no value yet.
    pub fn holds_edits(&self) -> bool {
        !self.edit.is_empty() || self.unkept().is_some()
    }

    /// What a save would do, and the document whose cell holds a text that is no value yet.
    pub fn tally(&self) -> Tally {
        let mut tally = self.edit.tally();
        let unkept = self.unkept().and(self.editing.as_ref());
        let counted = |row| self.edit.row_changed(row) || self.edit.is_new(row);
        if unkept.is_some_and(|editing| !counted(editing.row)) {
            tally.changed += 1;
            tally.cells += 1;
        }
        tally
    }

    /// These documents were saved, by the rows of `pending`: they hold what the server stored, or
    /// what was typed where it could not be read again, and no edits. Those deleted leave the grid.
    pub fn documents_saved(
        table: &mut TableState<Self>,
        pending: &Pending,
        saved: &[SavedDocument],
        cx: &mut Context<TableState<Self>>,
    ) -> Applied {
        let mut applied = Applied::default();
        let selection = Self::selection(table);
        let grid = table.delegate_mut();
        let Some(read) = grid.buffer.clone() else {
            return applied;
        };
        let mut stored = Vec::new();
        for saved in saved {
            let Some(row) = pending.row(saved.row) else {
                continue;
            };
            match saved.row {
                DocumentRow::Deleted(_) => {
                    applied.deleted += 1;
                    grid.edit.document_deleted(row);
                    continue;
                }
                DocumentRow::Changed(_) => applied.changed += 1,
                DocumentRow::New(_) => {
                    applied.new += 1;
                    applied.outside += usize::from(saved.outside_filter);
                }
            }
            let typed = || {
                let (buffer, at) = grid.document_of(row)?;
                buffer.document(at)
            };
            let Some(document) = saved.document.clone().or_else(typed) else {
                continue;
            };
            if !is_added(row) {
                grid.edit.document_settled(row);
                stored.push((row, document));
            } else if let Some(alone) = read.alone(document) {
                grid.edit.document_added(row, Arc::new(alone));
            }
        }
        read.replace_documents(stored);
        grid.rows_changed();
        grid.fill(cx);
        Self::select_again(table, selection, cx);
        cx.notify();
        applied
    }

    /// Read Again: `document` takes the place of the one at `row`, and what is typed goes into it.
    /// The places where it can't, and whether something is left to save.
    pub fn read_again(
        &mut self,
        row: usize,
        document: DocumentBytes,
    ) -> (Vec<Vec<DocumentStep>>, bool) {
        let read = self.read_of(row);
        let before = read.and_then(|(read, at)| read.alone(read.document(at)?));
        let typed = self.changes(row).to_vec();
        if !is_added(row) {
            if let Some(read) = &self.buffer {
                read.replace_documents([(row, document)]);
            }
        } else if let Some(alone) = self.buffer.as_ref().and_then(|it| it.alone(document)) {
            self.edit.document_added(row, Arc::new(alone));
        }
        let Some((read, at)) = self.read_of(row) else {
            return (Vec::new(), false);
        };
        let (mut changes, mut lost) = (Vec::new(), Vec::new());
        for change in typed {
            let place = change.at.clone();
            match read.with_change(at, &changes, change) {
                Some(Ok(with)) => changes = with,
                _ => lost.push(place),
            }
        }
        let edited = EditedDocument::new(&read, at, changes);
        let left = edited.is_some();
        self.edit.put_document(row, edited);
        if let Some(before) = before.filter(|_| left) {
            self.edit.document_read_again(row, Arc::new(before));
        }
        (lost, left)
    }
}

/// The place of a kind in the list; that of the last one, which stands for those left out, for one
/// the list does not have.
fn current(kinds: &[qd_core::TypedKind], kind: &str) -> usize {
    let at = kinds.iter().position(|known| known.name == kind);
    at.unwrap_or(kinds.len().saturating_sub(1))
}

/// Text over more than one line, and a value with values inside, go into the large editor.
pub(super) fn is_large(value: &Value, text: &str) -> bool {
    matches!(value, Value::Json(_)) || !edit::one_line(&Value::Text(text.to_owned()))
}

/// Why `text` is no value, as sentences. In a text of more than one line it starts with the line.
fn said(problem: &ValueProblem, text: &str) -> SharedString {
    let problem = match problem {
        ValueProblem::Value(message) => return message.clone().into(),
        ValueProblem::Notation(problem) => problem,
    };
    let message = match &problem.kind {
        TextProblemKind::Syntax(message) => message.clone(),
        TextProblemKind::Stage(stage) => stage.to_string(),
    };
    let message = match text.contains('\n') {
        true => t!(
            "documents.at_line",
            line = problem.place(text).0,
            message = message
        )
        .into(),
        false => message,
    };
    sentences(&message).into()
}

#[cfg(test)]
mod tests {
    use qd_core::{TextProblem, TextProblemKind, TypedKind};

    use super::{ValueProblem, current, said};

    #[test]
    fn a_problem_names_its_line_only_when_there_are_more() {
        let problem = |text: &str, at: usize| {
            let kind = TextProblemKind::Syntax("put quotes around text, as in `'two'`".into());
            let at = at..at + 3;
            said(&ValueProblem::Notation(TextProblem { at, kind }), text)
        };
        assert_eq!(
            problem("{a: two}", 4),
            "Put quotes around text, as in 'two'."
        );
        assert_eq!(
            problem("{\n  a: two\n}", 7),
            "Line 2: put quotes around text, as in 'two'."
        );
    }

    #[test]
    fn a_kind_the_list_does_not_have_is_the_last_one() {
        let kind = |name| TypedKind { name, note: "" };
        let kinds = [kind("string"), kind("int"), kind("Other")];
        assert_eq!(current(&kinds, "int"), 1);
        assert_eq!(current(&kinds, "uuid"), 2);
        assert_eq!(current(&[], "uuid"), 0);
    }
}
