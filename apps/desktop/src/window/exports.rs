//! The exports of the main window: Export Result from its dialog to the tab that writes the file,
//! of a result or of a collection, and Export Collection of the tree.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::*;
use qd_core::CollectionName;
use qd_engine::Metadata;
use qd_export::{InsertOptions, existing_files};
use qd_store::{ConnectionId, DocumentsPage, ExportChoices, SavedConnection};
use rust_i18n::t;

use super::{Ask, MainWindow};
use crate::bridge::EngineBridge;
use crate::catalogs::Catalogs;
use crate::collection_tab::CollectionView;
use crate::connect;
use crate::dialog::{self, Confirm, Dismiss};
use crate::documents_tab::DocumentsView;
use crate::documents_tab::export::file_rows;
use crate::export::{
    self, DocumentsSource, ExportDialog, ExportEvent, FileRows, InsertTable, PointsFile,
};
use crate::export_form::file_options;
use crate::export_tables::{Start, TablesDialog, TablesEvent, TablesStart, TablesTarget};
use crate::result;
use crate::tab::QueryTab;
use crate::tables_run::{Counts, RunEvent, TablesRun};
use crate::ui::button::Look;
use crate::ui::toast::{Toast, UnderWay};
use crate::ui::{self, Tone};

/// The Export dialog, and the result it is about.
pub(super) struct ExportOpen {
    pub(super) dialog: Entity<ExportDialog>,
    of: ExportOf,
    /// The rows of Export Selection…, as loaded, in the order they show.
    picked: Option<Arc<[usize]>>,
    connection: String,
    _subscription: Subscription,
    /// The columns of the result's table, for SQL INSERT.
    _columns: Option<Task<()>>,
    /// The points a sort leaves out may be counted after the dialog opens.
    _left_out: Option<Subscription>,
}

/// What an export writes.
#[derive(Clone)]
enum ExportOf {
    Result {
        tab: Entity<QueryTab>,
        slot: u64,
    },
    Collection(Entity<CollectionView>),
    Documents(Entity<DocumentsView>),
    /// Every document of a collection, whose tab may not be open yet.
    Whole(ConnectionId, CollectionName),
}

impl ExportOf {
    fn connection(&self, cx: &App) -> Option<ConnectionId> {
        match self {
            Self::Result { tab, .. } => tab.read(cx).connection(),
            Self::Collection(view) => Some(view.read(cx).connection()),
            Self::Documents(view) => Some(view.read(cx).connection()),
            Self::Whole(connection, _) => Some(*connection),
        }
    }
}

/// A result that goes to `path` once the window has every answer.
struct ResultExport {
    of: ExportOf,
    path: PathBuf,
    choices: ExportChoices,
    insert: Option<InsertOptions>,
    /// Of a collection: with its vectors.
    vectors: bool,
    picked: Option<Arc<[usize]>>,
    saved: Option<SavedConnection>,
}

impl ResultExport {
    fn start(self, main: &mut MainWindow, window: &mut Window, cx: &mut Context<MainWindow>) {
        let Self {
            of,
            path,
            choices,
            insert,
            vectors,
            picked,
            saved,
        } = self;
        match of {
            ExportOf::Result { tab, slot } => tab.update(cx, |tab, cx| {
                tab.export(slot, path, choices, insert, picked, saved, window, cx)
            }),
            ExportOf::Collection(view) => view.update(cx, |view, cx| {
                view.export(path, choices, vectors, picked, saved, window, cx)
            }),
            ExportOf::Documents(view) => view.update(cx, |view, cx| {
                view.export(path, choices, picked, saved, window, cx)
            }),
            ExportOf::Whole(connection, name) => {
                let Some(saved) = saved else {
                    return;
                };
                let page = DocumentsPage::Data;
                let ix = main.documents_tab(connection, &name, page, window, cx);
                if let Some(view) = main.tabs[ix].documents() {
                    view.update(cx, |view, cx| {
                        view.export_collection(path, choices, &saved, window, cx)
                    });
                }
                main.activate(ix, window, cx);
            }
        }
    }
}

/// Files an export would replace, and the export.
pub(super) struct ReplaceFiles {
    there: Vec<PathBuf>,
    result: ResultExport,
}

/// What the question before quitting says about the exports running: those of `tabs` tabs, and
/// Export Tables.
pub(super) fn quit_exports(
    tables: Option<Counts>,
    tabs: usize,
) -> Option<(SharedString, SharedString)> {
    let Some(counts) = tables else {
        return match tabs {
            0 => None,
            1 => Some((
                t!("export_tables.quit_result_title_one").into(),
                t!("export_tables.quit_result_explanation_one").into(),
            )),
            tabs => Some((
                t!("export_tables.quit_result_title", count = tabs).into(),
                t!("export_tables.quit_result_explanation").into(),
            )),
        };
    };
    let title = match counts.total - counts.done - counts.failed {
        1 => t!("export_tables.quit_title_one"),
        left => t!("export_tables.quit_title", count = result::count(left)),
    };
    let explanation = match tabs {
        0 => t!("export_tables.quit_explanation"),
        _ => t!("export_tables.quit_both_explanation"),
    };
    Some((title.into(), explanation.into()))
}

impl MainWindow {
    /// Export… of the shown result: its footer, the grid's menu, `Cmd+Shift+E`.
    pub(crate) fn open_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_export_of(false, window, cx);
    }

    /// Export Selection… of the bar of picked rows: the same dialog, for those rows.
    pub(crate) fn open_export_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_export_of(true, window, cx);
    }

    fn open_export_of(&mut self, picked: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        if let Some(view) = self.active_collection().cloned() {
            return self.open_points_export(view, picked, window, cx);
        }
        if let Some(view) = self.active_documents().cloned() {
            return self.open_documents_export(view, picked, window, cx);
        }
        let Some(tab) = self.active_query().cloned() else {
            return;
        };
        let saved = self
            .active_connection(cx)
            .and_then(|id| self.sidebar.read(cx).connection(id))
            .cloned();
        let connection = saved
            .as_ref()
            .map(|saved| saved.name.clone())
            .unwrap_or_default();
        let opened = {
            let tab = tab.read(cx);
            tab.results().shown_slot().and_then(|slot| {
                let insert = tab.insert_for(slot.id, cx)?;
                let title = tab.title();
                let (source, unsaved) = tab.export_source(slot.id, saved.as_ref(), cx)?;
                let subtitle = match slot.number {
                    None => t!("export.subtitle", tab = title, connection = connection),
                    Some(_) => t!(
                        "export.subtitle_result",
                        tab = title,
                        result = slot.title(),
                        connection = connection
                    ),
                };
                let every = FileRows {
                    subtitle: subtitle.into(),
                    short_floats: tab.short_floats(slot.id, &source, saved.as_ref()),
                    source,
                    unsaved_rows: unsaved,
                    skipped: tab.skipped_rows(slot.id, None, cx),
                };
                if !picked {
                    return Some((title, slot.id, None, every, None, insert));
                }
                let rows = tab.picked_rows(slot.id, cx)?;
                let (source, unsaved) = tab.picked_source(slot.id, &rows, cx)?;
                let of = match slot.number {
                    None => title.to_string(),
                    Some(_) => format!("{title} · {}", slot.title()),
                };
                let picked = FileRows {
                    subtitle: t!(
                        "export.subtitle_selection",
                        rows = result::count(rows.len()),
                        of = of
                    )
                    .into(),
                    short_floats: tab.short_floats(slot.id, &source, saved.as_ref()),
                    source,
                    unsaved_rows: unsaved,
                    skipped: tab.skipped_rows(slot.id, Some(&rows), cx),
                };
                Some((title, slot.id, Some(rows), picked, Some(every), insert))
            })
        };
        let Some((title, slot, picked, shown, every, insert)) = opened else {
            return;
        };
        self.picker = None;
        let choices = self.index.export.clone().unwrap_or_default();
        let table = insert.table.clone();
        let dialog =
            cx.new(|cx| ExportDialog::new(choices, title, shown, insert, every, window, cx));
        let columns = saved
            .zip(table)
            .map(|(saved, table)| Self::read_insert_columns(&dialog, saved, table, cx));
        self.export_dialog = Some(ExportOpen {
            _subscription: Self::follow_export(&dialog, window, cx),
            dialog,
            of: ExportOf::Result { tab, slot },
            picked,
            connection,
            _columns: columns,
            _left_out: None,
        });
        cx.notify();
    }

    fn follow_export(
        dialog: &Entity<ExportDialog>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(dialog, window, |this, _, event, window, cx| match event {
            ExportEvent::Export(choices, table) => {
                this.export_to_file(choices.clone(), table.clone(), window, cx)
            }
            ExportEvent::Closed => this.close_dialogs(window, cx),
        })
    }

    /// The same dialog for the points of a collection.
    fn open_points_export(
        &mut self,
        view: Entity<CollectionView>,
        picked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let read = view.read(cx);
        let id = read.connection();
        let connection = match self.sidebar.read(cx).connection(id) {
            Some(saved) => saved.name.clone(),
            None => self.deleted.get(&id).cloned().unwrap_or_default(),
        };
        let Some(every) = read.file_rows(None, &connection) else {
            return;
        };
        let picked = picked.then(|| read.picked_rows(cx)).flatten();
        let rows = picked
            .as_ref()
            .and_then(|picked| read.file_rows(Some(picked.len()), &connection));
        let (shown, every) = match rows {
            Some(rows) => (rows, Some(every)),
            None => (every, None),
        };
        let points = PointsFile::new(read.no_vectors(), read.left_out_of_file());
        let title = read.title();
        self.picker = None;
        let choices = self.index.export.clone().unwrap_or_default();
        let dialog =
            cx.new(|cx| ExportDialog::of_points(choices, title, shown, points, every, window, cx));
        let left_out = cx.observe(&view, |this, view, cx| {
            if let Some(open) = &this.export_dialog {
                let left_out = view.read(cx).left_out_of_file();
                open.dialog
                    .update(cx, |dialog, cx| dialog.set_left_out(left_out, cx));
            }
        });
        self.export_dialog = Some(ExportOpen {
            _subscription: Self::follow_export(&dialog, window, cx),
            dialog,
            of: ExportOf::Collection(view),
            picked,
            connection,
            _columns: None,
            _left_out: Some(left_out),
        });
        cx.notify();
    }

    /// The same dialog for the documents of the part in front.
    fn open_documents_export(
        &mut self,
        view: Entity<DocumentsView>,
        picked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let read = view.read(cx);
        let id = read.connection();
        let connection = match self.sidebar.read(cx).connection(id) {
            Some(saved) => saved.name.clone(),
            None => self.deleted.get(&id).cloned().unwrap_or_default(),
        };
        let Some(every) = read.file_rows(None, &connection, cx) else {
            return;
        };
        let picked = picked.then(|| read.picked_rows(cx)).flatten();
        let rows = picked
            .as_ref()
            .and_then(|picked| read.file_rows(Some(picked), &connection, cx));
        let (shown, every) = match rows {
            Some(rows) => (rows, Some(every)),
            None => (every, None),
        };
        let (name, tools) = (read.name().collection, read.file_tools());
        let choices = self.index.export.clone().unwrap_or_default();
        let dialog = cx.new(|cx| {
            ExportDialog::of_documents(choices, name.into(), shown, tools, every, window, cx)
        });
        self.show_documents_export(
            dialog,
            ExportOf::Documents(view),
            picked,
            connection,
            window,
            cx,
        );
    }

    fn show_documents_export(
        &mut self,
        dialog: Entity<ExportDialog>,
        of: ExportOf,
        picked: Option<Arc<[usize]>>,
        connection: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker = None;
        self.export_dialog = Some(ExportOpen {
            _subscription: Self::follow_export(&dialog, window, cx),
            dialog,
            of,
            picked,
            connection,
            _columns: None,
            _left_out: None,
        });
        cx.notify();
    }

    /// Export Collection… of the tree. A tab writes one file at a time, and says which.
    pub(super) fn open_collection_export(
        &mut self,
        saved: &SavedConnection,
        name: &CollectionName,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let writing = self.documents_at(saved.id, name, cx).and_then(|ix| {
            let exporting = self.tabs[ix].exporting(cx)?;
            Some((ix, t!("export.under_way", file = exporting.file())))
        });
        if let Some((ix, text)) = writing {
            self.activate(ix, window, cx);
            return self.toast(Toast::new(Tone::Warn, text), cx);
        }
        let title = name.to_string();
        let subtitle = t!("export.subtitle", tab = title, connection = saved.name);
        let rows = file_rows(subtitle.into(), DocumentsSource::Collection);
        let engine = cx.global::<EngineBridge>().engine();
        let texts = engine.document_texts(saved.config.kind);
        let tools = texts.map(|texts| texts.file_tools());
        let choices = self.index.export.clone().unwrap_or_default();
        let collection = name.collection.clone().into();
        let dialog = cx.new(|cx| {
            ExportDialog::of_documents(choices, collection, rows, tools, None, window, cx)
        });
        let of = ExportOf::Whole(saved.id, name.clone());
        self.show_documents_export(dialog, of, None, saved.name.clone(), window, cx);
    }

    /// Its tab was not closed, and the connection of a collection of the tree not deleted, while the
    /// dialog was open.
    fn is_still_there(&self, of: &ExportOf, cx: &App) -> bool {
        let tab = match of {
            ExportOf::Result { tab, .. } => tab.read(cx).id(),
            ExportOf::Collection(view) => view.read(cx).id(),
            ExportOf::Documents(view) => view.read(cx).id(),
            ExportOf::Whole(connection, _) => {
                return self.sidebar.read(cx).connection(*connection).is_some();
            }
        };
        self.position(tab, cx).is_some()
    }

    /// The columns of `table` for the dialog to say what the file leaves out and what it keeps.
    /// Without them it writes every column, as the CLI does for a table it cannot read.
    fn read_insert_columns(
        dialog: &Entity<ExportDialog>,
        saved: SavedConnection,
        table: InsertTable,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let metadata = Catalogs::of(&saved, cx);
        let opening = connect::connect_metadata(saved, metadata.clone(), cx);
        let runtime = cx.global::<EngineBridge>().runtime();
        let dialog = dialog.downgrade();
        cx.spawn(async move |_, cx| {
            if opening.await.is_err() {
                return;
            }
            let namespace = table.schema.unwrap_or_default();
            let name = table.table;
            let read = runtime.spawn(async move {
                metadata
                    .columns(&namespace, &[name.as_str()])
                    .await
                    .map(|mut found| found.remove(&name))
            });
            let Ok(Ok(Some(columns))) = read.await else {
                return;
            };
            let _ = dialog.update(cx, |dialog, cx| {
                dialog.set_table_columns(columns.to_vec(), cx)
            });
        })
    }

    /// Export… of the dialog: the choices are kept for next time, then macOS asks where.
    fn export_to_file(
        &mut self,
        choices: ExportChoices,
        table: Option<InsertTable>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.export_dialog.take() else {
            return;
        };
        let dialog = open.dialog.read(cx);
        let insert = dialog.insert().zip(table.as_ref()).map(|(insert, table)| {
            let heading = export::heading(&table.shown(insert.kind), &open.connection);
            export::insert_options(
                insert,
                table,
                dialog.table_columns(),
                choices.insert_one_row,
                Some(heading),
            )
        });
        let name = dialog.file_name(cx);
        let vectors = dialog.with_vectors();
        let picked = open.picked.filter(|_| !dialog.every_row());
        self.index.export = Some(choices.clone());
        self.save_index(cx);
        self.close_dialogs(window, cx);
        let of = open.of;
        if !self.is_still_there(&of, cx) {
            return;
        }
        let files = file_options(&choices);
        let name = export::display_name(&files.path(Path::new(&name)));
        let dir = self
            .export_dir
            .clone()
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"));
        let chosen = cx.prompt_for_new_path(&dir, Some(&name));
        let saved = of
            .connection(cx)
            .and_then(|id| self.sidebar.read(cx).connection(id))
            .cloned();
        self.export_work = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            let result = ResultExport {
                of,
                path: path.clone(),
                choices,
                insert,
                vectors,
                picked,
                saved,
            };
            // macOS asked about the name the user left in the panel, and no other.
            let asked = files.split_rows.is_none() && files.path(&path) == path;
            let paths = [path];
            let there = match asked {
                true => Vec::new(),
                // A folder that cannot be read fails the export, which says why.
                false => cx
                    .background_spawn(async move { existing_files(&paths, files) })
                    .await
                    .unwrap_or_default(),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.export_dir = result.path.parent().map(Path::to_path_buf);
                if there.is_empty() {
                    result.start(this, window, cx);
                } else if !this.dialog_open() {
                    let replace = ReplaceFiles { there, result };
                    this.ask(Ask::Replace(Box::new(replace)), window, cx);
                }
            });
        }));
    }

    /// The files there already that macOS did not ask about: one with `.gz` after the name chosen,
    /// or numbered ones beside it. Enter is Cancel, as in the question of macOS.
    pub(super) fn replace_dialog(
        &self,
        replace: &ReplaceFiles,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let names = export::display_names(&replace.there);
        let split = replace.result.choices.split;
        let (title, explanation): (SharedString, SharedString) = match names.as_slice() {
            [name] if !split => (
                t!("export.replace_title_one", file = name).into(),
                t!("export.replace_one", file = name).into(),
            ),
            names => {
                let there = match names {
                    [name] => t!("export.there_one", file = name),
                    names => t!("export.there", names = export::all_names(names)),
                };
                (
                    t!("export.replace_title").into(),
                    format!("{there} {}", t!("export.replace_numbers")).into(),
                )
            }
        };
        dialog::panel("replace-dialog", 440., cx)
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close_dialogs(window, cx)))
            .test_support()
            .child(dialog::heading().child(title))
            .child(
                dialog::explanation(explanation.clone(), cx)
                    .id("replace-explanation")
                    .test_support()
                    .aria_label(explanation),
            )
            .child(dialog::body())
            .child(
                dialog::footer(cx)
                    .child(div().flex_1())
                    .child(
                        ui::button::button(
                            "confirm-replace",
                            None,
                            t!("export.replace"),
                            Look::Danger,
                            cx,
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| this.replace_files(window, cx)),
                        ),
                    )
                    .child(
                        ui::button::button("cancel", None, t!("dialog.cancel"), Look::Primary, cx)
                            .track_focus(&self.enter_focus)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_dialogs(window, cx)),
                            ),
                    ),
            )
            .focus_trap("replace-dialog", &self.dialog_focus)
            .into_any_element()
    }

    fn replace_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Ask::Replace(replace)) = self.asking.take() {
            self.close_dialogs(window, cx);
            replace.result.start(self, window, cx);
        }
    }

    /// File › Export Tables…: the schema of the row selected in the tree, else the default one
    /// of the connection.
    pub(super) fn export_tables_of_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(run) = self.tables_run.clone() {
            return self.show_tables_run(run, window, cx);
        }
        let Some(saved) = self.menu_connection(window, cx) else {
            return;
        };
        let start = match self.sidebar.read(cx).selected_namespace() {
            Some(schema) if self.in_tree(window, cx) => Start::Schema(schema.to_owned()),
            _ => Start::Default,
        };
        let metadata = Catalogs::of(&saved, cx);
        self.open_export_tables(saved, metadata, start, window, cx);
    }

    /// While an export runs, its list opens instead.
    pub(super) fn open_export_tables(
        &mut self,
        saved: SavedConnection,
        metadata: Metadata,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() || self.copy_run.is_some() {
            return;
        }
        if let Some(run) = self.tables_run.clone() {
            return self.show_tables_run(run, window, cx);
        }
        self.picker = None;
        let target = TablesTarget {
            folder: self.index.export_folders.get(&saved.id).cloned(),
            saved,
            metadata,
            start,
        };
        let choices = self.index.export.clone().unwrap_or_default();
        let dialog = cx.new(|cx| TablesDialog::new(target, choices, window, cx));
        let subscription =
            cx.subscribe_in(
                &dialog,
                window,
                |this, dialog, event, window, cx| match event {
                    TablesEvent::Start => {
                        if let Some(start) = dialog.update(cx, |dialog, _| dialog.take_start()) {
                            this.run_export_tables(start, window, cx);
                        }
                    }
                    TablesEvent::Closed => this.close_dialogs(window, cx),
                },
            );
        self.tables_dialog = Some((dialog, subscription));
        cx.notify();
    }

    fn run_export_tables(
        &mut self,
        start: TablesStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.index.export = Some(start.choices.clone());
        // JSON has no room for a name that is not UTF-8.
        if start.folder.to_str().is_some() {
            self.index
                .export_folders
                .insert(start.saved.id, start.folder.clone());
        }
        self.save_index(cx);
        let run = cx.new(|cx| TablesRun::new(start, cx));
        cx.subscribe_in(&run, window, |this, run, event, window, cx| match event {
            RunEvent::Hidden => {
                this.close_dialogs(window, cx);
                this.tell_under_way(cx);
            }
            RunEvent::Ended => this.tables_ended(run, window, cx),
        })
        .detach();
        cx.observe(&run, |this, _, cx| this.tell_under_way(cx))
            .detach();
        self.tables_dialog = None;
        self.tables_run = Some(run.clone());
        self.set_busy(cx);
        self.show_tables_run(run, window, cx);
    }

    fn show_tables_run(
        &mut self,
        run: Entity<TablesRun>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        self.picker = None;
        let focus = run.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        self.tables_shown = Some(run);
        cx.notify();
    }

    /// For a button of a toast, which may be about an export older than the last.
    fn showing(
        run: &Entity<TablesRun>,
        cx: &mut Context<Self>,
    ) -> impl Fn(&mut Window, &mut App) + 'static + use<> {
        let run = run.clone();
        ui::listen(cx, move |this: &mut Self, window, cx| {
            this.show_tables_run(run.clone(), window, cx)
        })
    }

    /// The toast of the running export, with its progress, or of the running copy: one of them runs
    /// at a time.
    pub(super) fn tell_under_way(&self, cx: &mut Context<Self>) {
        let under_way = self.tables_run.as_ref().map(|run| {
            let (on_show, cancelled) = (Self::showing(run, cx), run.clone());
            let run = run.read(cx);
            let counts = run.counts();
            let ended = counts.done + counts.failed;
            UnderWay {
                icon: IconName::Download,
                text: t!(
                    "export_tables.toast_running",
                    connection = run.connection_name(),
                    done = result::count(ended),
                    total = result::count(counts.total)
                )
                .into(),
                done: ended as f32 / counts.total.max(1) as f32,
                cancelling: run.cancelling(),
                on_show: Rc::new(on_show),
                on_cancel: Rc::new(move |_, cx| cancelled.update(cx, |run, cx| run.cancel(cx))),
            }
        });
        let under_way = under_way.or_else(|| self.copy_under_way(cx));
        self.toasts
            .update(cx, |toasts, cx| toasts.under_way(under_way, cx));
    }

    fn tables_ended(
        &mut self,
        run: &Entity<TablesRun>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tables_run = None;
        self.set_busy(cx);
        self.tell_under_way(cx);
        self.settle_quit(window, cx);
        // Its list says it.
        if self.tables_shown.as_ref() == Some(run) {
            return;
        }
        let Some((tone, text)) = run.read(cx).outcome() else {
            return;
        };
        let mut toast = Toast::new(tone, text);
        if tone != Tone::Ok {
            toast = toast.action(t!("toast.show"), Self::showing(run, cx));
        }
        if matches!(tone, Tone::Ok | Tone::Warn)
            && let Some(file) = run.read(cx).first_file()
        {
            toast = toast.action(
                crate::system::on_linux(
                    t!("export.show_in_finder"),
                    t!("export.show_in_finder_linux"),
                ),
                move |_, cx| cx.reveal_path(&file),
            );
        }
        self.toast(toast, cx);
    }
}
