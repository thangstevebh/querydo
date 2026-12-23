//! Copy Tables of the main window: from the menus to the dialog, the copy in the background, its
//! toast, its end and its entry of History.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::*;
use qd_engine::Metadata;
use qd_store::{ConnectionId, CopyTarget, SavedConnection};
use rust_i18n::t;

use super::MainWindow;
use crate::catalogs::Catalogs;
use crate::copy_run::{CopyRun, CopyRunEvent, Counts};
use crate::copy_tables::{CopyDialog, CopyEvent, CopyOpen, CopySource, CopyStart, Target};
use crate::export_tables::Start;
use crate::folders;
use crate::history::{self, Recorder};
use crate::result;
use crate::sidebar::Busy;
use crate::ui::toast::{Toast, UnderWay};
use crate::ui::{self, Tone};

/// What the question before quitting says about a copy that runs, beside the exports of `tabs`
/// tabs.
pub(super) fn quit_copy(counts: Counts, tabs: usize) -> (SharedString, SharedString) {
    let title = match counts.total - counts.done - counts.failed {
        1 => t!("copy_tables.quit_title_one"),
        left => t!("copy_tables.quit_title", count = result::count(left)),
    };
    let explanation = match tabs {
        0 => t!("copy_tables.quit_explanation"),
        _ => t!("copy_tables.quit_both_explanation"),
    };
    (title.into(), explanation.into())
}

impl MainWindow {
    /// File › Copy Tables To…: the schema of the row selected in the tree, else the default one
    /// of the connection.
    pub(super) fn copy_tables_of_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(run) = self.copy_run.clone() {
            return self.show_copy_run(run, window, cx);
        }
        let Some(saved) = self.menu_connection(window, cx) else {
            return;
        };
        let start = match self.sidebar.read(cx).selected_namespace() {
            Some(schema) if self.in_tree(window, cx) => Start::Schema(schema.to_owned()),
            _ => Start::Default,
        };
        let metadata = Catalogs::of(&saved, cx);
        self.open_copy_tables(saved, metadata, start, window, cx);
    }

    /// While a copy runs, its list opens instead; while Export Tables runs, nothing.
    pub(super) fn open_copy_tables(
        &mut self,
        saved: SavedConnection,
        metadata: Metadata,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() || self.tables_run.is_some() {
            return;
        }
        if let Some(run) = self.copy_run.clone() {
            return self.show_copy_run(run, window, cx);
        }
        self.picker = None;
        let open = CopyOpen {
            targets: self.copy_targets(&saved, cx),
            last: self.index.copy.get(&saved.id).cloned(),
            source: CopySource {
                saved,
                metadata,
                start,
            },
        };
        let dialog = cx.new(|cx| CopyDialog::new(open, window, cx));
        let subscription =
            cx.subscribe_in(
                &dialog,
                window,
                |this, dialog, event, window, cx| match event {
                    CopyEvent::Start => {
                        if let Some(start) = dialog.update(cx, |dialog, _| dialog.take_start()) {
                            this.run_copy(start, window, cx);
                        }
                    }
                    CopyEvent::Closed => this.close_dialogs(window, cx),
                },
            );
        self.copy_dialog = Some((dialog, subscription));
        cx.notify();
    }

    /// The connections of the same kind of database in the order of the tree, those tables never go
    /// to among them, off with the reason. Where a connection has one schema, as on SQLite, the
    /// source is not there.
    fn copy_targets(&self, source: &SavedConnection, cx: &App) -> Vec<Target> {
        let sidebar = self.sidebar.read(cx);
        let listing = sidebar.listing();
        let itself = source
            .config
            .kind
            .sql()
            .is_some_and(|kind| kind.capabilities().several_namespaces);
        let mut connections: Vec<&SavedConnection> = sidebar
            .connections()
            .into_iter()
            .flatten()
            .filter(|saved| saved.config.kind == source.config.kind)
            .filter(|saved| itself || saved.id != source.id)
            .collect();
        connections.sort_by_cached_key(|saved| folders::place(&listing.folders, saved.folder));
        connections
            .into_iter()
            .map(|saved| Target {
                refusal: listing
                    .copy_refusal(saved)
                    .map(|refusal| refusal.sentence().into()),
                environment: sidebar.environment_of(saved).cloned(),
                saved: saved.clone(),
            })
            .collect()
    }

    fn run_copy(&mut self, start: CopyStart, window: &mut Window, cx: &mut Context<Self>) {
        let target = CopyTarget {
            connection: start.target.id,
            namespace: start.into.clone(),
        };
        self.index.copy.insert(start.source.id, target);
        self.save_index(cx);
        let run = cx.new(|cx| CopyRun::new(start, cx));
        cx.subscribe_in(&run, window, |this, run, event, window, cx| match event {
            CopyRunEvent::Hidden => {
                this.close_dialogs(window, cx);
                this.tell_under_way(cx);
            }
            CopyRunEvent::Ended => this.copy_ended(run, window, cx),
            CopyRunEvent::ShowInTree => {
                let (id, into) = {
                    let run = run.read(cx);
                    (run.target, run.into_schema().to_owned())
                };
                this.close_dialogs(window, cx);
                this.show_in_tree(id, &into, window, cx);
            }
        })
        .detach();
        cx.observe(&run, |this, _, cx| this.tell_under_way(cx))
            .detach();
        self.copy_dialog = None;
        self.copy_run = Some(run.clone());
        self.set_busy(cx);
        self.show_copy_run(run, window, cx);
    }

    /// The sidebar greys out the one of Export Tables and Copy Tables that cannot run now.
    pub(super) fn set_busy(&self, cx: &mut Context<Self>) {
        let busy = match (&self.tables_run, &self.copy_run) {
            (Some(_), _) => Some(Busy::Exporting),
            (None, Some(_)) => Some(Busy::Copying),
            (None, None) => None,
        };
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_busy(busy, cx));
    }

    fn show_copy_run(&mut self, run: Entity<CopyRun>, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        self.picker = None;
        let focus = run.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        self.copy_shown = Some(run);
        cx.notify();
    }

    /// For a button of a toast, which may be about a copy older than the last.
    fn showing_copy(
        run: &Entity<CopyRun>,
        cx: &mut Context<Self>,
    ) -> impl Fn(&mut Window, &mut App) + 'static + use<> {
        let run = run.clone();
        ui::listen(cx, move |this: &mut Self, window, cx| {
            this.show_copy_run(run.clone(), window, cx)
        })
    }

    /// Show in Tree: the Tables branch of the schema the tables went to, with the sidebar shown
    /// and the focus in it.
    fn show_in_tree(
        &mut self,
        id: ConnectionId,
        namespace: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.show_sidebar {
            self.show_sidebar = true;
        }
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.show_tables(id, namespace, cx);
            window.focus(sidebar.focus_handle(), cx);
        });
        cx.notify();
    }

    fn showing_in_tree(
        run: &Entity<CopyRun>,
        cx: &mut Context<Self>,
    ) -> impl Fn(&mut Window, &mut App) + 'static + use<> {
        let (id, into) = {
            let run = run.read(cx);
            (run.target, run.into_schema().to_owned())
        };
        ui::listen(cx, move |this: &mut Self, window, cx| {
            this.close_dialogs(window, cx);
            this.show_in_tree(id, &into, window, cx)
        })
    }

    /// The toast of the running copy, with its progress.
    pub(super) fn copy_under_way(&self, cx: &mut Context<Self>) -> Option<UnderWay> {
        let run = self.copy_run.as_ref()?;
        let (on_show, cancelled) = (Self::showing_copy(run, cx), run.clone());
        let run = run.read(cx);
        let counts = run.counts();
        let ended = counts.done + counts.failed;
        Some(UnderWay {
            icon: IconName::ArrowRightToLine,
            text: t!(
                "copy_tables.toast_running",
                from = run.from_name(),
                to = run.to_name(),
                done = result::count(ended),
                total = result::count(counts.total)
            )
            .into(),
            done: ended as f32 / counts.total.max(1) as f32,
            cancelling: run.cancelling(),
            on_show: Rc::new(on_show),
            on_cancel: Rc::new(move |_, cx| cancelled.update(cx, |run, cx| run.cancel(cx))),
        })
    }

    fn copy_ended(&mut self, run: &Entity<CopyRun>, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_run = None;
        self.set_busy(cx);
        self.tell_under_way(cx);
        self.settle_quit(window, cx);
        let (target, into, entry) = {
            let run = run.read(cx);
            (run.target, run.into_schema().to_owned(), run.entry())
        };
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.tables_changed(target, &into, cx));
        let saved = self.sidebar.read(cx).connection(target).cloned();
        if let (Some(entry), Some(saved)) = (entry, saved) {
            let recorder = Recorder::new(history::Target::of(&saved), cx);
            if let Some(recorder) = recorder {
                recorder.copied(
                    entry.text,
                    entry.started_at,
                    entry.duration,
                    entry.status,
                    entry.rows,
                    entry.error,
                );
            }
        }
        // Its list says it.
        if self.copy_shown.as_ref() == Some(run) {
            return;
        }
        let Some((tone, text)) = run.read(cx).outcome() else {
            return;
        };
        let mut toast = Toast::new(tone, text);
        if tone != Tone::Ok {
            toast = toast.action(t!("toast.show"), Self::showing_copy(run, cx));
        }
        if matches!(tone, Tone::Ok | Tone::Warn) && run.read(cx).copied_any() {
            toast = toast.action(
                t!("copy_tables.show_in_tree"),
                Self::showing_in_tree(run, cx),
            );
        }
        self.toast(toast, cx);
    }
}
