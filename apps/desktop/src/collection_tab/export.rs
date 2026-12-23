//! Export… of a collection: the points shown, from memory when all of them are loaded, else read
//! again on a connection of the export's own, with the filter and the sort they were read with.
//! Similar points and the rows picked go to the file as they show.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use gpui_kit::*;
use qd_core::{IndexKind, PointQuery};
use qd_engine::RunState;
use qd_store::{CollectionPage, ExportChoices, SavedConnection};
use rust_i18n::t;

use super::{CollectionView, Shown};
use crate::bridge::EngineBridge;
use crate::connect;
use crate::export::{self, Claim, FileRows, PointsSource, Shared, Skipped, Source, Via};
use crate::export_file::{
    self, Exported, Exporting, FileJob, PickedRow, Reading, Rows, Unit, write_export,
};
use crate::export_form::file_options;
use crate::point_filter;
use crate::result::count;
use crate::ui::Tone;

/// An export ended, or could not start: a toast says it, with the file to show.
pub struct ExportEnded(pub Tone, pub SharedString, pub Option<PathBuf>);

impl EventEmitter<ExportEnded> for CollectionView {}

impl CollectionView {
    pub fn exporting(&self) -> Option<&Exporting> {
        self.exporting.as_ref()
    }

    /// The export writes the points in the grid, whose line says how far it is.
    pub fn export_in_view(&self) -> bool {
        self.record.page == CollectionPage::Data
            && self
                .exporting
                .as_ref()
                .zip(self.shown.as_ref())
                .is_some_and(|(exporting, shown)| exporting.slot == slot(shown))
    }

    pub fn can_export(&self) -> bool {
        self.record.page == CollectionPage::Data
            && self.work.is_none()
            && self.exporting.is_none()
            && self
                .shown
                .as_ref()
                .is_some_and(|shown| shown.status.loaded > 0)
    }

    /// The rows picked, as loaded, in the order they show.
    pub fn picked_rows(&self, cx: &App) -> Option<Arc<[usize]>> {
        let grid = self.shown.as_ref()?.table.read(cx).delegate();
        let rows: Vec<usize> = grid
            .picked_shown()
            .into_iter()
            .map(|at| grid.row_at(at))
            .collect();
        (!rows.is_empty()).then(|| rows.into())
    }

    /// What the Export dialog says of the points shown, or of so many of them `picked`.
    pub fn file_rows(&self, picked: Option<usize>, connection: &str) -> Option<FileRows> {
        let shown = self.shown.as_ref().filter(|_| self.can_export())?;
        let title = self.title();
        let source = match picked {
            Some(points) => PointsSource::Picked { points },
            None => self.points_source(shown),
        };
        let subtitle = match picked {
            Some(points) => t!(
                "export_points.subtitle_selection",
                points = count(points),
                of = title
            ),
            None => t!("export.subtitle", tab = title, connection = connection),
        };
        Some(FileRows {
            subtitle: subtitle.into(),
            source: Source::Points(source),
            unsaved_rows: 0,
            skipped: Skipped::default(),
            short_floats: false,
        })
    }

    fn points_source(&self, shown: &Shown) -> PointsSource {
        let loaded = shown.status.loaded;
        if shown.sent.similar.is_some() {
            return PointsSource::Similar { points: loaded };
        }
        let more = shown.status.state != RunState::Done;
        match self.deleted && more {
            true => PointsSource::Deleted { points: loaded },
            false => PointsSource::List {
                loaded,
                more,
                filtered: shown.sent.filter.is_some(),
            },
        }
    }

    /// Why no file of the tab can have the vectors.
    pub fn no_vectors(&self) -> Option<SharedString> {
        if self.deleted {
            return Some(t!("export_points.vectors_deleted").into());
        }
        self.no_similar()
            .is_some()
            .then(|| t!("export_points.no_vectors").into())
    }

    /// The points the sort leaves out of the file, once counted.
    pub fn left_out_of_file(&self) -> Option<String> {
        let (points, order) = self.left_out()?;
        let date = self
            .info
            .as_ref()
            .and_then(|info| info.index(&order.key))
            .is_some_and(|index| index.kind == IndexKind::Datetime);
        let key = point_filter::column_of_key(&order.key);
        let said = match (points, date) {
            (1, false) => t!("export_points.left_out_one", key = key),
            (1, true) => t!("export_points.left_out_one_date", key = key),
            (points, false) => t!(
                "export_points.left_out",
                points = count(points as usize),
                key = key
            ),
            (points, true) => t!(
                "export_points.left_out_date",
                points = count(points as usize),
                key = key
            ),
        };
        Some(said.into())
    }

    /// Writes the points shown to `path`, or those `picked`; the tab goes on meanwhile. Another
    /// export writing `path` keeps this one from starting.
    #[allow(clippy::too_many_arguments)]
    pub fn export(
        &mut self,
        path: PathBuf,
        choices: ExportChoices,
        vectors: bool,
        picked: Option<Arc<[usize]>>,
        saved: Option<SavedConnection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(shown) = self.shown.as_ref().filter(|_| self.can_export()) else {
            return;
        };
        let files = file_options(&choices);
        let path = files.path(&path);
        let first = files.file(&path, 1);
        let Some(claim) = Claim::take(&first) else {
            let text = t!("export.same_file", file = export::display_name(&first));
            cx.emit(ExportEnded(Tone::Warn, text.into(), None));
            return;
        };
        let again = picked.is_none() && self.points_source(shown).reads_again(vectors);
        let opening = saved
            .filter(|_| again)
            .map(|saved| connect::open_points(&saved, cx));
        let again = opening.is_some();
        let query = PointQuery {
            filter: shown.sent.filter.clone(),
            order: shown.sent.order.clone(),
            with_vectors: vectors,
            ..PointQuery::default()
        };
        let total = picked
            .as_ref()
            .map_or(shown.status.loaded, |picked| picked.len());
        let loaded = match picked {
            Some(picked) => {
                Rows::Picked(picked.iter().map(|&row| PickedRow::Loaded(row)).collect())
            }
            None => Rows::Loaded,
        };
        let shared = Arc::new(Shared::default());
        let job = FileJob {
            path: path.clone(),
            files,
            choices: (choices, None),
            run: shown.run.clone(),
            shared: shared.clone(),
            stored: HashMap::new(),
            saved: (HashSet::new(), Vec::new()),
            claim,
        };
        let slot = slot(shown);
        let name = self.record.collection.clone();
        let shown_path = path.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let (rows, own) = match opening {
                None => (loaded, None),
                Some(opening) => match opening.await {
                    Ok((points, _)) => {
                        let own = Reading::Points(points.clone());
                        let _ = this.update(cx, |this, _| {
                            if let Some(exporting) = &mut this.exporting {
                                exporting.own = Some(own.clone());
                            }
                        });
                        (Rows::Points(points, name, Box::new(query)), Some(own))
                    }
                    Err(failure) => {
                        drop(job);
                        let ended = Exported::failed(failure.reason.to_string());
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
        self.exporting = Some(Exporting {
            slot,
            unit: Unit::Points,
            path: shown_path,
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
        let Some(exporting) = self.exporting.take() else {
            return;
        };
        let split = exporting.files.split_rows.is_some();
        let said = ended.said(Unit::Points, &exporting.path, split);
        cx.emit(ExportEnded(said.tone, said.whole(), said.file));
        cx.notify();
    }

    /// Cancel of the export's line, whatever else the tab reads.
    pub fn cancel_export(&mut self, cx: &mut Context<Self>) {
        let Some(exporting) = &mut self.exporting else {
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
    pub fn stop_export(&mut self) {
        if let Some(exporting) = self.exporting.take() {
            exporting.stop();
        }
    }
}

/// The read an export is of.
fn slot(shown: &Shown) -> u64 {
    shown.table.entity_id().as_u64()
}
