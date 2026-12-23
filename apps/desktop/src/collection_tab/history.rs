//! A collection in the history: what is kept of a read with a filter, of a search for similar
//! points and of a Run of Visualize, and the tab filled from one again, waiting for Run.

use gpui_kit::*;
use qd_core::PointFilter;
use qd_store::{CollectionPage, PointsRead};

use super::{Area, CollectionView, Conditions, Sent};
use crate::history::{PointsAsked, Recorder, Target};
use crate::json_layout;
use crate::table_tab;

impl CollectionView {
    /// The entry of a read about to be sent; `None` for one the history leaves out.
    pub(super) fn entry(&self, sent: &Sent, visualize: bool, cx: &App) -> Option<PointsAsked> {
        let filter = match &sent.filter {
            Some(PointFilter::Json(text)) => Some(text.clone()),
            Some(PointFilter::Form(form)) => Some(self.words.as_ref()?.filter_json(form)),
            None => None,
        }
        .filter(|filter| json_layout::compact(filter).as_deref() != Some("{}"));
        if filter.is_none() && sent.similar.is_none() {
            return None;
        }
        let read = PointsRead {
            collection: self.record.collection.clone(),
            filter,
            order: sent.order.clone(),
            similar: sent.similar.clone(),
            visualize,
        };
        let recorder = Recorder::new(Target::of(self.saved.as_ref()?), cx)?;
        Some(recorder.points(&read))
    }

    /// Open Collection of an entry: its conditions take the place of the tab's, and nothing is
    /// read until Run. The points shown stay, but not under the bar of another search.
    pub fn fill(&mut self, read: &PointsRead, window: &mut Window, cx: &mut Context<Self>) {
        self.close_map_menu(window, cx);
        let page = match read.visualize {
            true => CollectionPage::Visualize,
            false => CollectionPage::Data,
        };
        self.set_page(page, window, cx);
        self.waits = false;
        let mut kept = self.kept(read);
        if read.visualize {
            kept.order = self.order.clone();
            if let Some(similar) = &mut self.similar {
                similar.first.again = true;
            }
        } else if let Some(similar) = &read.similar {
            self.fill_similar(similar, window, cx);
        } else {
            self.leave_read(cx);
            self.end_search(window, cx);
            self.problem = None;
            self.area = Area::NotLoaded;
            self.waits = true;
        }
        self.put_conditions(kept, window, cx);
        self.save(cx);
        cx.notify();
    }

    fn kept(&self, read: &PointsRead) -> Conditions {
        let text = read.filter.as_deref().map_or_else(String::new, |filter| {
            json_layout::compact(filter).unwrap_or_else(|| table_tab::one_line(filter).into_owned())
        });
        let known = self.words.as_ref().zip(self.info.as_ref());
        let form = match known {
            _ if text.is_empty() => Some(Default::default()),
            Some((words, info)) => words.filter_form(info, &text).ok(),
            None => None,
        };
        let json = form.is_none();
        Conditions {
            arrays: form.iter().flat_map(|form| self.arrays_of(form)).collect(),
            form: form.unwrap_or_default(),
            json,
            pending: (json && known.is_none()).then(|| text.clone()),
            text: if json { text } else { String::new() },
            order: read.order.clone(),
        }
    }

    /// The tab was filled from the history, and its list waits for Run.
    pub fn waits_for_run(&self) -> bool {
        self.waits
    }
}
