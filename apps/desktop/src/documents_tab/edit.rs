//! Edits of the documents in Data: what may be edited, the commands that save them, and what the
//! server made of those. They go over a connection of their own; the read of the grid goes on.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::table::{TableEvent, TableState};
use gpui_kit::*;
use qd_core::{DocumentBytes, Error};
use qd_engine::{
    DeletedDocument, DocumentEdits, DocumentProblem, DocumentSaveError, DocumentSavePlan,
    DocumentsHandle, DocumentsSaved, EditedDocument,
};
use qd_store::{DocumentsPage, SavedConnection};
use rust_i18n::t;
use tokio::task::JoinHandle;

use super::{DocumentsView, Sent};
use crate::bridge::EngineBridge;
use crate::connect;
use crate::edit::documents::{self as edits, DocumentTarget, Ways};
use crate::edit::{EditNotice, Editability, Pending};
use crate::grid::ResultGrid;
use crate::history::{Recorder, Target};
use crate::reading::{Stop, Work, failure_text};
use crate::result_view::Table;
use crate::ui::Tone;

type Grid = TableState<ResultGrid>;

/// A save ended; true when nothing is left to save.
pub struct SaveEnded(pub bool);

impl EventEmitter<SaveEnded> for DocumentsView {}

/// The connection a save waited for is there.
pub struct Connected;

impl EventEmitter<Connected> for DocumentsView {}

/// What Review & Save… comes to.
pub enum Review {
    NoEdits,
    /// The grid says why.
    Refused,
    NotConnected,
    Ready(Arc<DocumentSavePlan>),
}

/// One request about the edits, at a time.
pub(super) struct Saving {
    pub work: Work,
    documents: DocumentsHandle,
    /// Read Again of one document: nothing is written.
    reads: bool,
}

/// A save nobody knows the end of, for Check Again.
pub(super) struct Unsettled {
    documents: DocumentsHandle,
    plan: Arc<DocumentSavePlan>,
    pending: Pending,
    recorder: Option<Recorder>,
}

impl DocumentsView {
    /// Whether the documents of a read can be edited, for its grid.
    pub(super) fn editability(&self, page: DocumentsPage, sent: &Sent) -> Editability {
        let Some(documents) = &self.part(page).documents else {
            return Editability::Checking;
        };
        let Some(collection) = &self.collection else {
            return Editability::No(t!("documents.read_only_not_listed").into());
        };
        match documents.editable(collection, &sent.read()) {
            Ok(()) => Editability::Documents(DocumentTarget {
                name: self.name(),
                texts: documents.texts(),
            }),
            Err(why) => Editability::No(why.to_string().into()),
        }
    }

    /// A double-click on a cell.
    pub(super) fn cell_opened(
        &mut self,
        table: &Table,
        event: &TableEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let TableEvent::DoubleClickedCell(row, col) = event else {
            return;
        };
        let grid = table.read(cx).delegate();
        let (row, col) = (grid.row_at(*row), grid.result_col(*col));
        if let Some(col) = col.filter(|_| self.takes_edits()) {
            table.update(cx, |table, cx| {
                let _ = ResultGrid::begin_edit(table, row, col, window, cx);
            });
        }
    }

    /// Nothing under way would take the edit away, or is saving those there are.
    pub fn takes_edits(&self) -> bool {
        self.saving.is_none() && self.front().work.is_none() && !self.bulk_holds()
    }

    pub(super) fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// The commands of a save are on their way: what they come to is not known yet.
    pub fn is_writing(&self) -> bool {
        self.saving.as_ref().is_some_and(|saving| !saving.reads)
    }

    /// The documents in front, while they take edits.
    fn edited_table(&self) -> Option<Table> {
        let of_documents = self.page() != DocumentsPage::Properties;
        let shown = self.front().shown.as_ref();
        let shown = shown.filter(|_| of_documents && self.takes_edits())?;
        Some(shown.table.clone())
    }

    fn data_table(&self) -> Option<&Table> {
        self.data.shown.as_ref().map(|shown| &shown.table)
    }

    /// Does `act` on the cell selected, or the one right-clicked when it comes from a `menu`.
    fn on_cell(
        &mut self,
        menu: bool,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Grid, (usize, usize), &mut Context<Grid>),
    ) {
        let Some(table) = self.edited_table() else {
            return;
        };
        table.update(cx, |table, cx| {
            if let Some(cell) = ResultGrid::target_cell(table, menu) {
                act(table, cell, cx);
            }
        });
        cx.notify();
    }

    /// `Enter` in the grid, or Edit Cell of the menu.
    pub fn edit_cell(&mut self, menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.on_cell(menu, cx, |table, (row, col), cx| {
            let _ = ResultGrid::begin_edit(table, row, col, window, cx);
        });
    }

    pub fn set_null(&mut self, menu: bool, cx: &mut Context<Self>) {
        self.on_cell(menu, cx, |table, (row, col), cx| {
            let _ = ResultGrid::set_null(table, row, col, cx);
        });
    }

    /// Remove Key of the menu.
    pub fn remove_key(&mut self, cx: &mut Context<Self>) {
        self.on_cell(true, cx, |table, (row, col), cx| {
            let _ = ResultGrid::remove_key(table, row, col, cx);
        });
    }

    pub fn revert_cell(&mut self, cx: &mut Context<Self>) {
        self.on_cell(true, cx, |table, (row, col), cx| {
            ResultGrid::revert(table, row, col, cx);
        });
    }

    /// Add Row, Duplicate Row, and Delete Row or Restore Row, on the rows picked, or on the one
    /// right-clicked when it comes from a `menu`.
    fn on_rows(&mut self, cx: &mut Context<Self>, act: impl FnOnce(&mut Grid, &mut Context<Grid>)) {
        if let Some(table) = self.edited_table() {
            table.update(cx, act);
            cx.notify();
        }
    }

    pub fn add_row(&mut self, menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.on_rows(cx, |table, cx| {
            let _ = ResultGrid::add_row(table, menu, window, cx);
        });
    }

    pub fn duplicate_row(&mut self, menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.on_rows(cx, |table, cx| {
            let _ = ResultGrid::duplicate_rows(table, menu, window, cx);
        });
    }

    pub fn delete_row(&mut self, menu: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.on_rows(cx, |table, cx| {
            let _ = ResultGrid::delete_rows(table, menu, window, cx);
        });
    }

    pub fn undo_edit(&mut self, cx: &mut Context<Self>) {
        if let Some(table) = self.edited_table() {
            table.update(cx, ResultGrid::undo);
            cx.notify();
        }
    }

    /// Discard of the edit bar, Discard Edits after a save that failed, and of the question before
    /// the documents go.
    pub fn discard_edits(&mut self, cx: &mut Context<Self>) {
        if self.is_writing() {
            return;
        }
        self.saving = None;
        self.unsettled = None;
        if let Some(table) = self.data_table().cloned() {
            table.update(cx, ResultGrid::discard_edits);
            cx.notify();
        }
    }

    /// Edits not saved: the yellow dot of the tab. None of a collection that is gone, as nothing
    /// can save them.
    pub fn has_edits(&self, cx: &App) -> bool {
        let grid = self.data_table().map(|table| table.read(cx).delegate());
        !self.outlives() && grid.is_some_and(|grid| grid.holds_edits())
    }

    /// Whether the documents of Data can be edited, once they are there; never those of Pipeline.
    pub fn edit_state<'a>(&'a self, cx: &'a App) -> Option<&'a Editability> {
        let part = match self.page() {
            DocumentsPage::Pipeline => &self.pipeline,
            DocumentsPage::Data | DocumentsPage::Properties => &self.data,
        };
        let shown = part.shown.as_ref()?;
        Some(&shown.table.read(cx).delegate().edit.state)
    }

    /// Before the documents go: how many have edits, the one of the cell being edited included.
    pub fn edits_at_stake(&mut self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        if self.outlives() {
            return 0;
        }
        if let Some(table) = self.data_table().cloned() {
            table.update(cx, |table, cx| {
                let _ = ResultGrid::keep_edit(table, false, window, cx);
            });
        }
        self.unsaved_rows(cx)
    }

    /// Documents with edits not saved.
    pub fn unsaved_rows(&self, cx: &App) -> usize {
        let grid = self.data_table().map(|table| table.read(cx).delegate());
        grid.map_or(0, |grid| grid.tally().rows())
    }

    /// The commands that would save the edits, or why there are none. `server`: the name of the
    /// connection, for the messages of the save.
    pub fn review(
        &mut self,
        server: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Review {
        let Some(table) = self.data_table().cloned() else {
            return Review::NoEdits;
        };
        if self.page() != DocumentsPage::Data {
            return Review::NoEdits;
        }
        if self.outlives() {
            return Review::Refused;
        }
        let kept = table.update(cx, |table, cx| {
            ResultGrid::keep_edit(table, true, window, cx)
        });
        if kept.is_err() {
            return Review::Refused;
        }
        if table.read(cx).delegate().edit.is_empty() {
            return Review::NoEdits;
        }
        if !self.takes_edits() || table.read(cx).delegate().tally().too_many() {
            return Review::Refused;
        }
        let Some(documents) = self.data.documents.clone() else {
            return Review::NotConnected;
        };
        let Some((edits, pending)) = self.edits(&table, server, cx) else {
            return Review::Refused;
        };
        match documents.prepare_save(edits) {
            // Every change is of a value to the same value.
            Ok(plan) if plan.commands().len() == 0 => Review::Refused,
            Ok(plan) => {
                table.update(cx, |table, _| {
                    table.delegate_mut().edit.pending = Some(pending);
                });
                Review::Ready(Arc::new(plan))
            }
            Err(error) => {
                self.save_refused(&table, &pending, &error, cx);
                Review::Refused
            }
        }
    }

    /// The edits by the numbers the grid shows, which are what the messages name, and the rows of
    /// the grid those stand for.
    fn edits(&self, table: &Table, server: String, cx: &App) -> Option<(DocumentEdits, Pending)> {
        let shown = self.data.shown.as_ref()?;
        let grid = table.read(cx).delegate();
        let edit = &grid.edit;
        let mut pending = Pending::default();
        let mut read = |row: usize| {
            let (buffer, at) = grid.read_of(row)?;
            let number = grid.engine_row(row);
            pending.rows.insert(number, row);
            Some((number, buffer.document(at)?))
        };
        let mut documents: Vec<EditedDocument> = Vec::new();
        for (row, edited) in edit.documents() {
            if edit.is_new(row) || edit.is_deleted(row) {
                continue;
            }
            let (row, document) = read(row)?;
            documents.push(EditedDocument {
                row,
                document,
                changes: edited.changes.clone(),
            });
        }
        documents.sort_by_key(|document| document.row);
        let mut deleted: Vec<DeletedDocument> = Vec::new();
        for &row in edit.deleted_rows() {
            let (row, document) = read(row)?;
            deleted.push(DeletedDocument { row, document });
        }
        deleted.sort_by_key(|document| document.row);
        pending.added = grid.new_rows().to_vec();
        let inserted = pending.added.iter().map(|&row| {
            let changes = edit.document(row).map(|edited| edited.changes.clone());
            edit.added_document(row)?
                .to_insert(changes.unwrap_or_default())
        });
        let edits = DocumentEdits {
            name: self.name(),
            collection: self.collection.clone()?,
            server,
            filter: shown.sent.filter.clone(),
            documents,
            deleted,
            inserted: inserted.collect::<Option<_>>()?,
        };
        Some((edits, pending))
    }

    /// Opens a connection for a save that has none.
    pub fn connect_to_save(&mut self, saved: &SavedConnection, cx: &mut Context<Self>) {
        if self.data.work.is_some() || self.saving.is_some() {
            return;
        }
        let opening = connect::open_documents(saved, self.memory.clone(), cx);
        let task = cx.spawn(async move |this, cx| {
            let opened = opening.await;
            let _ = this.update(cx, |this, cx| match opened {
                Ok((documents, _)) => {
                    this.data.work = None;
                    this.data.problem = None;
                    this.data.documents = Some(documents);
                    cx.emit(Connected);
                    cx.notify();
                }
                Err(failure) => {
                    this.stopped(DocumentsPage::Data, Stop::NotConnected(failure), cx);
                    cx.emit(SaveEnded(false));
                }
            });
        });
        self.data.work = Some(Work::new(saved.name.clone(), task, cx));
        cx.notify();
    }

    /// Sends the commands the user read.
    pub fn save(
        &mut self,
        plan: Arc<DocumentSavePlan>,
        saved: &SavedConnection,
        cx: &mut Context<Self>,
    ) {
        if !self.takes_edits() {
            return;
        }
        let Some(documents) = self.data.documents.clone() else {
            return self.cannot_save(cx);
        };
        let recorder = Recorder::new(Target::of(saved), cx);
        let table = self.data_table().cloned();
        let pending = table.and_then(|table| {
            table.update(cx, |table, _| table.delegate_mut().edit.pending.take())
        });
        self.start_save(
            Unsettled {
                documents,
                plan,
                pending: pending.unwrap_or_default(),
                recorder,
            },
            false,
            cx,
        );
    }

    /// There is no connection to save over.
    pub fn cannot_save(&mut self, cx: &mut Context<Self>) {
        let text = t!("documents.not_connected");
        self.tell(EditNotice::new(Tone::Err, text), cx);
        cx.emit(SaveEnded(false));
    }

    /// Check Again, after a save nobody knows the end of.
    pub fn check_save(&mut self, cx: &mut Context<Self>) {
        if !self.takes_edits() {
            return;
        }
        if let Some(unsettled) = self.unsettled.take() {
            self.start_save(unsettled, true, cx);
        }
    }

    fn start_save(&mut self, save: Unsettled, check: bool, cx: &mut Context<Self>) {
        let Some(table) = self.data_table().cloned() else {
            return;
        };
        self.unsettled = None;
        table.update(cx, |table, cx| {
            table.delegate_mut().edit.notice = None;
            cx.notify();
        });
        let bridge = cx.global::<EngineBridge>();
        // Begun here and not when the runtime comes to it, so that a cancel right after is not lost.
        let answer: JoinHandle<Result<DocumentsSaved, DocumentSaveError>> = {
            let runtime = bridge.runtime();
            let _in = runtime.enter();
            match check {
                true => bridge.spawn(save.documents.check_save()),
                false => bridge.spawn(save.documents.save(Arc::clone(&save.plan))),
            }
        };
        let documents = save.documents.clone();
        let task = cx.spawn(async move |this, cx| {
            let stopped = |_| Err(DocumentSaveError::Query(stopped()));
            let answer = answer.await.unwrap_or_else(stopped);
            let _ = this.update(cx, |this, cx| this.save_ended(&table, save, answer, cx));
        });
        self.saving = Some(Saving {
            work: Work::new(String::new(), task, cx),
            documents,
            reads: false,
        });
        cx.notify();
    }

    fn save_ended(
        &mut self,
        table: &Table,
        save: Unsettled,
        answer: Result<DocumentsSaved, DocumentSaveError>,
        cx: &mut Context<Self>,
    ) {
        let since = self.saving.take().map(|saving| saving.work.since);
        let took = since.map_or(Duration::ZERO, |since| since.elapsed());
        let (saved, took) = match &answer {
            Ok(saved) => (&saved.documents[..], saved.elapsed),
            Err(error) => (error.saved(), took),
        };
        let done = table.update(cx, |table, cx| {
            ResultGrid::documents_saved(table, &save.pending, saved, cx)
        });
        if done.new + done.deleted > 0 {
            self.filter.count = None;
        }
        if let Some(recorder) = &save.recorder {
            let sent = edits::sent(&save.plan, saved);
            recorder.documents_saved(save.plan.collection(), sent, took);
        }
        match answer {
            Ok(_) => {
                let text = edits::saved_text(save.plan.collection(), &done, took);
                self.tell(EditNotice::new(Tone::Ok, text), cx);
            }
            Err(error) => {
                self.save_refused(table, &save.pending, &error, cx);
                if let DocumentSaveError::Unknown { .. } = error {
                    self.unsettled = Some(save);
                }
            }
        }
        cx.emit(SaveEnded(!self.has_edits(cx)));
        cx.notify();
    }

    /// Why a save did not end as asked, over the grid, and the cell it is about.
    fn save_refused(
        &mut self,
        table: &Table,
        pending: &Pending,
        error: &DocumentSaveError,
        cx: &mut Context<Self>,
    ) {
        let refused = match error {
            DocumentSaveError::Document {
                row,
                problem: DocumentProblem::Refused(refusal),
            }
            | DocumentSaveError::Stopped {
                row,
                problem: DocumentProblem::Refused(refusal),
                ..
            } if !refusal.busy => pending.row(*row).map(|row| (row, &refusal.keys)),
            _ => None,
        };
        // Nothing was saved, and the next save opens another connection.
        if let DocumentSaveError::Query(error) = error
            && connect::is_lost(error)
        {
            connect::close_readers(self.data.documents.take(), cx);
        }
        let all_there = matches!(
            error,
            DocumentSaveError::Interrupted { not_saved, .. } if not_saved.is_empty()
        );
        let tone = match all_there {
            true => Tone::Info,
            false => Tone::Err,
        };
        let mut notice = EditNotice::new(tone, error.to_string());
        notice.ways = edits::ways(error, pending);
        table.update(cx, |table, cx| {
            let grid = table.delegate_mut();
            if let Some((row, keys)) = refused {
                grid.edit.refuse_document(row, keys);
            }
            cx.notify();
        });
        self.tell(notice, cx);
    }

    fn tell(&self, notice: EditNotice, cx: &mut Context<Self>) {
        if let Some(table) = self.data_table() {
            table.clone().update(cx, |table, cx| {
                table.delegate_mut().edit.notice = Some(notice);
                cx.notify();
            });
        }
        cx.notify();
    }

    /// Read Again beside a document another program changed: that one alone, and what is typed in
    /// it stays.
    pub fn read_row_again(&mut self, row: usize, cx: &mut Context<Self>) {
        if !self.takes_edits() {
            return;
        }
        let Some(table) = self.data_table().cloned() else {
            return;
        };
        let read = table.read(cx).delegate().read_of(row);
        let document = read.and_then(|(buffer, at)| buffer.document(at));
        let (Some(documents), Some(document)) = (self.data.documents.clone(), document) else {
            let text = t!("documents.not_connected");
            return self.tell(EditNotice::new(Tone::Err, text), cx);
        };
        let (name, from) = (self.name(), documents.clone());
        let reading = cx
            .global::<EngineBridge>()
            .spawn(async move { from.read_again(&name, &document).await });
        let task = cx.spawn(async move |this, cx| {
            let read = reading.await.unwrap_or_else(|_| Err(stopped()));
            let _ = this.update(cx, |this, cx| this.row_came(&table, row, read, cx));
        });
        self.saving = Some(Saving {
            work: Work::new(String::new(), task, cx),
            documents,
            reads: true,
        });
        cx.notify();
    }

    fn row_came(
        &mut self,
        table: &Table,
        row: usize,
        read: Result<Option<DocumentBytes>, Error>,
        cx: &mut Context<Self>,
    ) {
        self.saving = None;
        let number = table.read(cx).delegate().engine_row(row) + 1;
        let notice = match read {
            Ok(Some(document)) => {
                let text = table.update(cx, |table, cx| {
                    cx.notify();
                    let grid = table.delegate_mut();
                    let (lost, left) = grid.read_again(row, document);
                    match grid.edit.is_deleted(row) {
                        true => t!("documents.read_again_to_delete", row = number).into(),
                        false => edits::read_again_text(number, &lost, left),
                    }
                });
                EditNotice::new(Tone::Info, text)
            }
            Ok(None) => {
                let text = t!("documents.read_again_gone", row = number);
                let mut notice = EditNotice::new(Tone::Err, text);
                notice.ways.discard = true;
                notice
            }
            Err(error) => {
                if connect::is_lost(&error) {
                    connect::close_readers(self.data.documents.take(), cx);
                }
                let mut notice = EditNotice::new(Tone::Err, failure_text(&error));
                notice.ways = Ways {
                    read_again: Some(row),
                    discard: true,
                    check_again: false,
                };
                notice
            }
        };
        self.tell(notice, cx);
    }

    /// `⌘.` while a save or Read Again is under way: true when one was.
    pub(super) fn cancel_save(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(saving) = &mut self.saving else {
            return false;
        };
        let (documents, reads) = (saving.documents.clone(), saving.reads);
        saving.work.cancelling = true;
        drop(cx.global::<EngineBridge>().spawn(async move {
            match reads {
                true => documents.cancel().await,
                false => documents.cancel_save().await,
            }
        }));
        cx.notify();
        true
    }

    /// Cancel of the question before another sort reads the documents again: the sort is that of
    /// the documents shown. A filter keeps its text, as it is one typed.
    pub fn keep_order(&mut self, cx: &mut Context<Self>) {
        let shown = self.data.shown.as_ref();
        if let Some(order) = shown.map(|shown| shown.sent.order.clone())
            && order != self.record.order
        {
            self.record.order = order;
            self.keep_sort();
            cx.emit(super::Changed);
            cx.notify();
        }
    }
}

fn stopped() -> Error {
    Error::ConnectionLost {
        message: t!("connection.engine_stopped").into_owned(),
    }
}
