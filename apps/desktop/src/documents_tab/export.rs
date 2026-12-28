//! Export… of a collection of documents: those of the part in front, from memory when all of them
//! are loaded, else read again on a connection of the export's own, as they were asked for. The
//! rows picked go to the file as they show. Export Collection… of the tree has the tab write every
//! document, whatever it shows.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::*;
use qd_core::{DocumentQuery, FileTools};
use qd_engine::{FileDocument, RunState};
use qd_store::{DocumentsPage, ExportChoices, SavedConnection};
use rust_i18n::t;

use super::{DocumentsView, Shown};
use crate::connect;
use crate::edit::is_added;
use crate::export::{self, AfterStage, DocumentsOf, DocumentsSource, FileRows, Skipped};
use crate::export_file::{DocumentsRead, Exporting, Reading, Rows, Unit};
use crate::grid::ResultGrid;
use crate::reader_export::{ExportEnded, Exports, Source, What};
use crate::result::count;
use crate::ui::Tone;

impl EventEmitter<ExportEnded> for DocumentsView {}

impl Exports for DocumentsView {
    fn export_slot(&mut self) -> &mut Option<Exporting> {
        &mut self.exporting
    }
}

impl DocumentsView {
    pub fn exporting(&self) -> Option<&Exporting> {
        self.exporting.as_ref()
    }

    /// The export writes the documents in the grid, whose line says how far it is.
    pub fn export_in_view(&self) -> bool {
        let shown = self.exported_part();
        let both = self.exporting.as_ref().zip(shown);
        both.is_some_and(|(exporting, shown)| exporting.slot == slot(shown))
    }

    pub fn can_export(&self, cx: &App) -> bool {
        self.exporting.is_none()
            && self.front().work.is_none()
            && self
                .exported_part()
                .is_some_and(|shown| shown.table.read(cx).delegate().database_rows() > 0)
    }

    /// The programs of the database that write and read a file of its documents.
    pub fn file_tools(&self) -> Option<FileTools> {
        Some(self.filter.texts()?.file_tools())
    }

    /// The documents of the part in front.
    fn exported_part(&self) -> Option<&Shown> {
        match self.record.page {
            DocumentsPage::Data | DocumentsPage::Pipeline => self.front().shown.as_ref(),
            DocumentsPage::Properties => None,
        }
    }

    /// The rows picked, as loaded or added, in the order they show.
    pub fn picked_rows(&self, cx: &App) -> Option<Arc<[usize]>> {
        let grid = self.exported_part()?.table.read(cx).delegate();
        let picked = grid.picked_shown().into_iter();
        let rows: Vec<usize> = picked.map(|at| grid.row_at(at)).collect();
        (!rows.is_empty()).then(|| rows.into())
    }

    /// What the Export dialog says of the documents shown, or of those `picked`.
    pub fn file_rows(
        &self,
        picked: Option<&[usize]>,
        connection: &str,
        cx: &App,
    ) -> Option<FileRows> {
        let shown = self.exported_part().filter(|_| self.can_export(cx))?;
        let grid = shown.table.read(cx).delegate();
        let skipped = grid.edit.skipped(picked);
        let name = self.name().to_string();
        let (subtitle, source, unsaved_rows) = match picked {
            Some(rows) => {
                let documents = rows.len() - skipped.new;
                let unsaved = rows.iter().filter(|row| grid.edit.unsaved_in_file(**row));
                let subtitle = t!(
                    "export_documents.subtitle_selection",
                    documents = count(documents),
                    of = name
                );
                let source = DocumentsSource::Picked { documents };
                (subtitle, source, unsaved.count())
            }
            None => {
                let tally = grid.tally();
                (
                    t!("export.subtitle", tab = name, connection = connection),
                    self.source_of(shown, cx),
                    tally.changed + tally.deleted,
                )
            }
        };
        Some(FileRows {
            unsaved_rows,
            skipped,
            ..file_rows(subtitle.into(), source)
        })
    }

    fn source_of(&self, shown: &Shown, cx: &App) -> DocumentsSource {
        let grid = shown.table.read(cx).delegate();
        let loaded = grid.database_rows();
        let more = shown.status.state != RunState::Done || grid.is_cut();
        if self.deleted && more {
            return DocumentsSource::Deleted { documents: loaded };
        }
        if self.outlives() && more {
            return DocumentsSource::Gone { documents: loaded };
        }
        let of = match &shown.sent.ran {
            Some(ran) => DocumentsOf::Pipeline {
                after: ran.stopped_after().map(|(stage, of, name)| AfterStage {
                    stage,
                    of,
                    name: name.to_owned(),
                }),
            },
            None if shown.sent.filter.is_some() => DocumentsOf::Filter,
            None => DocumentsOf::Collection,
        };
        DocumentsSource::Read { loaded, more, of }
    }

    /// Writes the documents shown to `path`, or those `picked`; the tab goes on meanwhile. Another
    /// export writing `path` keeps this one from starting.
    pub fn export(
        &mut self,
        path: PathBuf,
        choices: ExportChoices,
        picked: Option<Arc<[usize]>>,
        saved: Option<SavedConnection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(shown) = self.exported_part().filter(|_| self.can_export(cx)) else {
            return;
        };
        let Some(target) = self.target(path, choices, cx) else {
            return;
        };
        let again = picked.is_none() && self.source_of(shown, cx).reads_again();
        let picked = in_file(shown.table.read(cx).delegate(), picked.as_deref());
        let loaded = shown.status.loaded;
        let total = picked.as_ref().map_or(loaded, |picked| picked.len());
        let columns = self.columns(cx);
        let from = match saved.filter(|_| again) {
            None => Source::Memory(Rows::LoadedDocuments(shown.run.clone(), picked, columns)),
            Some(saved) => {
                let read = DocumentsRead {
                    name: self.name(),
                    query: DocumentQuery {
                        read: shown.sent.read(),
                        limit: None,
                    },
                    columns: Some(columns),
                };
                self.read_for_file(read, &saved, cx)
            }
        };
        let what = What {
            unit: Unit::Documents,
            slot: slot(shown),
            total,
            from,
        };
        self.write(target, what, window, cx);
    }

    /// Export Collection… of the tree: every document of the collection, and nothing of what the
    /// tab shows changes. It writes one file at a time.
    pub fn export_collection(
        &mut self,
        path: PathBuf,
        choices: ExportChoices,
        saved: &SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(exporting) = &self.exporting {
            let text = t!("export.under_way", file = exporting.file());
            cx.emit(ExportEnded(Tone::Warn, text.into(), None));
            return;
        }
        let Some(target) = self.target(path, choices, cx) else {
            return;
        };
        let read = DocumentsRead {
            name: self.name(),
            query: DocumentQuery::default(),
            columns: None,
        };
        let from = self.read_for_file(read, saved, cx);
        let what = What {
            unit: Unit::Documents,
            slot: 0,
            total: 0,
            from,
        };
        self.write(target, what, window, cx);
    }

    fn read_for_file(
        &self,
        read: DocumentsRead,
        saved: &SavedConnection,
        cx: &mut Context<Self>,
    ) -> Source {
        let opening = connect::open_documents(saved, self.memory.clone(), cx);
        Source::Server(cx.spawn(async move |_, _| {
            let (documents, _) = opening.await.map_err(|failure| failure.reason)?;
            let rows = Rows::Documents(documents.clone(), Box::new(read));
            Ok((Reading::Documents(documents), rows))
        }))
    }
}

/// What the Export dialog says of `source`.
pub fn file_rows(subtitle: String, source: DocumentsSource) -> FileRows {
    FileRows {
        subtitle,
        source: export::Source::Documents(source),
        unsaved_rows: 0,
        skipped: Skipped::default(),
        short_floats: false,
    }
}

/// The documents of a file from memory: those of the rows `picked`, or all there are now. New ones
/// are not in the database; one a save added is, as the server stored it. `None` for those loaded.
fn in_file(grid: &ResultGrid, picked: Option<&[usize]>) -> Option<Arc<[FileDocument]>> {
    let edit = &grid.edit;
    let document = |row: usize| match is_added(row) {
        false => Some(FileDocument::Loaded(row)),
        true if edit.is_new(row) => None,
        true => Some(FileDocument::Added(edit.added_document(row)?.document(0)?)),
    };
    if let Some(picked) = picked {
        return Some(picked.iter().copied().filter_map(document).collect());
    }
    if edit.saved_rows() == (0, 0) {
        return None;
    }
    let there = |row: &usize| !edit.gone_rows().contains(row);
    let loaded = (0..grid.loaded()).filter(there);
    let added = edit.chains().values().flatten().copied().filter(there);
    Some(loaded.chain(added).filter_map(document).collect())
}

/// The read an export is of.
fn slot(shown: &Shown) -> u64 {
    shown.table.entity_id().as_u64()
}
