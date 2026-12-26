//! Export… of a collection: the points shown, from memory when all of them are loaded, else read
//! again on a connection of the export's own, with the filter and the sort they were read with.
//! Similar points and the rows picked go to the file as they show.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::*;
use qd_core::{IndexKind, PointQuery};
use qd_engine::RunState;
use qd_store::{CollectionPage, ExportChoices, SavedConnection};
use rust_i18n::t;

use super::{CollectionView, Shown};
use crate::connect;
use crate::export::{self, FileRows, PointsSource, Skipped};
use crate::export_file::{Exporting, PickedRow, Reading, Rows, Unit};
use crate::point_filter;
use crate::reader_export::{ExportEnded, Exports, Source, What};
use crate::result::count;

impl EventEmitter<ExportEnded> for CollectionView {}

impl Exports for CollectionView {
    fn export_slot(&mut self) -> &mut Option<Exporting> {
        &mut self.exporting
    }
}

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
            source: export::Source::Points(source),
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
        let Some(target) = self.target(path, choices, cx) else {
            return;
        };
        let again = picked.is_none() && self.points_source(shown).reads_again(vectors);
        let total = picked
            .as_ref()
            .map_or(shown.status.loaded, |picked| picked.len());
        let from = match (picked, saved.filter(|_| again)) {
            (Some(picked), _) => {
                let picked = picked.iter().map(|&row| PickedRow::Loaded(row)).collect();
                Source::Memory(Rows::Picked(shown.run.clone(), picked))
            }
            (None, None) => Source::Memory(Rows::Loaded(shown.run.clone())),
            (None, Some(saved)) => {
                let query = PointQuery {
                    filter: shown.sent.filter.clone(),
                    order: shown.sent.order.clone(),
                    with_vectors: vectors,
                    ..PointQuery::default()
                };
                let name = self.record.collection.clone();
                let opening = connect::open_points(&saved, cx);
                Source::Server(cx.spawn(async move |_, _| {
                    let (points, _) = opening.await.map_err(|failure| failure.reason)?;
                    let rows = Rows::Points(points.clone(), name, Box::new(query));
                    Ok((Reading::Points(points), rows))
                }))
            }
        };
        let what = What {
            unit: Unit::Points,
            slot: slot(shown),
            total,
            from,
        };
        self.write(target, what, window, cx);
    }
}

/// The read an export is of.
fn slot(shown: &Shown) -> u64 {
    shown.table.entity_id().as_u64()
}
