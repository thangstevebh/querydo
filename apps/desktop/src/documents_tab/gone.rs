//! A collection that went while the tab had documents of it. They stay, to be read, copied and
//! exported, as nothing else may have them any more; nothing is read or written.

use chrono::Local;
use gpui_kit::*;
use rust_i18n::t;

use super::{Changed, DocumentsView, PARTS, Shown};
use crate::edit::Editability;
use crate::reading::Area;
use crate::result::{Icon as MessageIcon, count};
use crate::result_view::{message_row, small_button};
use crate::ui::{self, Tone};
use crate::window::MainWindow;

pub(super) struct Gone {
    /// `shop.orders was dropped at 00:52.`
    said: SharedString,
}

impl DocumentsView {
    /// The tab only keeps what it read: its connection was deleted, or its collection is gone.
    pub fn is_over(&self) -> bool {
        self.deleted || self.gone.is_some()
    }

    /// The tab has documents of a collection that is gone.
    pub fn outlives(&self) -> bool {
        self.gone.is_some()
    }

    /// The app has just dropped the collection.
    pub fn collection_dropped(&mut self, cx: &mut Context<Self>) {
        let at = Local::now().format("%H:%M");
        let said = t!("gone.dropped", name = self.name(), time = at);
        self.collection_went(said.into(), cx);
    }

    /// The server was asked about the collection, and has none of that name.
    pub fn collection_not_found(&mut self, connection: &str, cx: &mut Context<Self>) {
        self.collection_went(self.not_found(connection), cx);
    }

    pub(super) fn not_found(&self, connection: &str) -> SharedString {
        t!("gone.found", name = self.name(), connection = connection).into()
    }

    fn collection_went(&mut self, said: SharedString, cx: &mut Context<Self>) {
        if self.is_over() || self.outlive(said, cx) {
            return;
        }
        self.drop_documents(cx);
        self.bulk_was_read();
        self.details = Default::default();
        for page in PARTS {
            self.part_mut(page).shown = None;
        }
        self.has_gone(cx);
    }

    /// Keeps the documents that the tab has of a collection that is gone; false when it has none.
    pub(super) fn outlive(&mut self, said: SharedString, cx: &mut Context<Self>) -> bool {
        let shown = PARTS
            .iter()
            .filter_map(|page| self.part(*page).shown.as_ref());
        let tables: Vec<_> = shown.map(|shown| shown.table.clone()).collect();
        let keeps = tables.iter().any(|table| {
            let grid = table.read(cx).delegate();
            grid.database_rows() > 0 || grid.holds_edits()
        });
        if !keeps {
            return false;
        }
        self.drop_documents(cx);
        self.gone = Some(Gone { said });
        self.unsettled = None;
        for table in tables {
            table.update(cx, |table, cx| {
                let edit = &mut table.delegate_mut().edit;
                edit.state = Editability::No(t!("gone.read_only").into());
                edit.notice = None;
                cx.notify();
            });
        }
        self.has_gone(cx);
        true
    }

    fn has_gone(&mut self, cx: &mut Context<Self>) {
        self.collection = None;
        for page in PARTS {
            let part = self.part_mut(page);
            part.area = Area::Gone;
            part.problem = None;
        }
        self.record.gone = true;
        cx.emit(Changed);
        cx.notify();
    }

    /// The collection is asked for again: it may be there by now.
    pub fn look_again(&mut self, cx: &mut Context<Self>) {
        if self.gone.is_none() {
            self.is_there(cx);
        }
    }

    /// The server has the collection: no part goes on saying that it is gone.
    pub(super) fn is_there(&mut self, cx: &mut Context<Self>) {
        for page in PARTS {
            let area = &mut self.part_mut(page).area;
            if *area == Area::Gone {
                *area = Area::NotLoaded;
            }
        }
        if std::mem::take(&mut self.record.gone) {
            cx.emit(Changed);
        }
    }
}

/// How many documents of a collection that is gone there are.
pub(super) fn documents(shown: &Shown, cx: &App) -> String {
    match shown.table.read(cx).delegate().database_rows() {
        1 => t!("documents.one").into(),
        there => t!("documents.loaded", documents = count(there)).into(),
    }
}

/// Over the documents of `shown`, or over Properties without them; none while the collection is
/// there.
pub(super) fn line(
    view: &DocumentsView,
    shown: Option<&Shown>,
    cx: &Context<MainWindow>,
) -> Option<AnyElement> {
    let gone = view.gone.as_ref()?;
    let there = shown.map(|shown| shown.table.read(cx).delegate().database_rows());
    let kept = match there {
        None => Some(t!("gone.properties")),
        Some(0) => None,
        Some(1) => Some(t!("gone.one")),
        Some(there) => Some(t!("gone.documents", documents = count(there))),
    };
    let text = match kept {
        Some(kept) => format!("{} {kept}", gone.said).into(),
        None => gone.said.clone(),
    };
    let export = there.filter(|there| *there > 0).map(|_| {
        let export = small_button("gone-export", None, t!("export.button").into(), cx)
            .on_click(cx.listener(|this, _, window, cx| this.open_export(window, cx)));
        ui::button::off(export, !view.can_export(cx))
    });
    let close = small_button("gone-close", None, t!("gone.close").into(), cx)
        .on_click(cx.listener(|this, _, window, cx| this.close_front(window, cx)));
    let buttons = export.into_iter().chain([close]).collect();
    let tone = Tone::Warn;
    let icon = MessageIcon::of(tone);
    Some(message_row("gone", tone, icon, text, None, buttons, cx))
}
