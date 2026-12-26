//! A collection of documents in the history: what is kept of a read with a filter or a sort and of
//! a pipeline, and the tab filled from one again, waiting for Run.

use gpui_kit::*;
use qd_store::{DocumentSort, DocumentsAsked, DocumentsPage, DocumentsRead, SavedConnection};

use super::{Changed, DocumentsView, Sent, sort};
use crate::history::{Recorder, Target};

impl DocumentsView {
    /// What the history keeps of a read, and with what; `None` for one that only looks at the
    /// collection.
    pub(super) fn kept_in_history(
        &self,
        sent: &Sent,
        saved: &SavedConnection,
        cx: &App,
    ) -> Option<(Recorder, DocumentsRead)> {
        let asked = match &sent.ran {
            Some(ran) => DocumentsAsked::Pipeline {
                stages: sent.text.clone(),
                up_to: ran.stopped_after().map(|(stage, ..)| stage),
            },
            None => DocumentsAsked::Filter {
                filter: sent
                    .filter
                    .as_ref()
                    .map(|_| self.one_line(sent.text.clone())),
                order: sort::asked_order(&sent.order),
            },
        };
        let read = DocumentsRead {
            name: self.name(),
            asked,
        };
        if read.is_plain() {
            return None;
        }
        Some((Recorder::new(Target::of(saved), cx)?, read))
    }

    /// Open Collection and Open Pipeline of an entry: its text and its sort take the place of the
    /// tab's, and nothing is read until Run. `⌘Z` brings the text back. The documents shown stay.
    pub fn fill(&mut self, read: &DocumentsRead, window: &mut Window, cx: &mut Context<Self>) {
        self.close_box(false, window, cx);
        match &read.asked {
            DocumentsAsked::Filter { filter, order } => {
                self.set_page(DocumentsPage::Data, window, cx);
                if self.is_blank() {
                    self.woken = false;
                }
                let order = order.iter().map(|by| DocumentSort {
                    key: by.path.clone(),
                    descending: by.descending,
                });
                let text = filter.clone().unwrap_or_default();
                self.replace_filter(text, Some(order.collect()), window, cx);
            }
            DocumentsAsked::Pipeline { stages, up_to } => {
                self.set_page(DocumentsPage::Pipeline, window, cx);
                self.fill_stages(stages, *up_to, window, cx);
            }
        }
        cx.emit(Changed);
        cx.notify();
    }
}
