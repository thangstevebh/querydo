//! The export of a tab that reads a collection without SQL: one file at a time, from memory, or
//! read again on a connection of the export's own while the tab goes on.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use gpui_kit::*;
use qd_export::FileOptions;
use qd_store::ExportChoices;
use rust_i18n::t;

use crate::bridge::EngineBridge;
use crate::export::{self, Claim, Shared, Via};
use crate::export_file::{self, Exported, Exporting, FileJob, Reading, Rows, Unit, write_export};
use crate::export_form::file_options;
use crate::ui::Tone;

/// An export ended, or could not start: a toast says it, with the file to show.
pub struct ExportEnded(pub Tone, pub SharedString, pub Option<PathBuf>);

/// A file no other export writes, until the export that has it ends.
pub(crate) struct Target {
    path: PathBuf,
    files: FileOptions,
    choices: ExportChoices,
    claim: Claim,
}

/// What goes to the file.
pub(crate) struct What {
    pub unit: Unit,
    /// The read of the grid it is of; 0 for one no grid shows.
    pub slot: u64,
    /// How many are loaded, or picked.
    pub total: usize,
    pub from: Source,
}

pub(crate) enum Source {
    Memory(Rows),
    /// Read again, once the connection of the export is open.
    Server(Task<Result<(Reading, Rows), SharedString>>),
}

pub(crate) trait Exports: EventEmitter<ExportEnded> + Sized + 'static {
    fn export_slot(&mut self) -> &mut Option<Exporting>;

    /// The file at `path`, unless another export is writing it, which the tab then says.
    fn target(
        &self,
        path: PathBuf,
        choices: ExportChoices,
        cx: &mut Context<Self>,
    ) -> Option<Target> {
        let files = file_options(&choices);
        let path = files.path(&path);
        let first = files.file(&path, 1);
        let Some(claim) = Claim::take(&first) else {
            let text = t!("export.same_file", file = export::display_name(&first));
            cx.emit(ExportEnded(Tone::Warn, text.into(), None));
            return None;
        };
        Some(Target {
            path,
            files,
            choices,
            claim,
        })
    }

    fn write(&mut self, target: Target, what: What, window: &mut Window, cx: &mut Context<Self>) {
        let Target {
            path,
            files,
            choices,
            claim,
        } = target;
        let What {
            unit,
            slot,
            total,
            from,
        } = what;
        let again = matches!(from, Source::Server(_));
        let shared = Arc::new(Shared::default());
        let job = FileJob {
            path: path.clone(),
            files,
            choices: (choices, None),
            shared: shared.clone(),
            stored: HashMap::new(),
            saved: (HashSet::new(), Vec::new()),
            claim,
        };
        let task = cx.spawn_in(window, async move |this, cx| {
            let (rows, own) = match from {
                Source::Memory(rows) => (rows, None),
                Source::Server(opening) => match opening.await {
                    Ok((own, rows)) => {
                        let _ = this.update(cx, |this, _| {
                            if let Some(exporting) = this.export_slot() {
                                exporting.own = Some(own.clone());
                            }
                        });
                        (rows, Some(own))
                    }
                    Err(reason) => {
                        drop(job);
                        let ended = Exported::failed(reason.to_string());
                        let _ = this.update(cx, |this, cx| this.export_ended(ended, cx));
                        return;
                    }
                },
            };
            let Ok(writing) = this.update(cx, |_, cx| {
                cx.global::<EngineBridge>()
                    .spawn(write_export(job, rows, own))
            }) else {
                return;
            };
            let tick = |cx: &mut AsyncWindowContext| this.update(cx, |_, cx| cx.notify()).is_ok();
            if let Some(ended) = export_file::follow(writing, cx, tick).await {
                let _ = this.update(cx, |this, cx| this.export_ended(ended, cx));
            }
        });
        *self.export_slot() = Some(Exporting {
            slot,
            unit,
            path,
            files,
            again,
            total,
            via: again.then_some(Via::NewConnection),
            holds_tab: false,
            stopping: false,
            own: None,
            runtime: cx.global::<EngineBridge>().runtime(),
            shared,
            _task: task,
        });
        cx.notify();
    }

    fn export_ended(&mut self, ended: Exported, cx: &mut Context<Self>) {
        let Some(exporting) = self.export_slot().take() else {
            return;
        };
        let split = exporting.files.split_rows.is_some();
        let said = ended.said(exporting.unit, &exporting.path, split);
        cx.emit(ExportEnded(said.tone, said.whole(), said.file));
        cx.notify();
    }

    /// Cancel of the export's line, whatever else the tab reads.
    fn cancel_export(&mut self, cx: &mut Context<Self>) {
        let Some(exporting) = self.export_slot() else {
            return;
        };
        // Its connection is not open yet, so there is no request to wait for.
        if exporting.again && exporting.own.is_none() {
            return self.export_ended(Exported::Cancelled { rows: 0, bytes: 0 }, cx);
        }
        exporting.shared.stop.store(true, Ordering::Relaxed);
        exporting.stopping = true;
        if let Some(own) = exporting.own.clone() {
            drop(cx.global::<EngineBridge>().spawn(own.cancel()));
        }
        cx.notify();
    }

    /// The tab or the app closes, and the file is not written.
    fn stop_export(&mut self) {
        if let Some(exporting) = self.export_slot().take() {
            exporting.stop();
        }
    }
}
