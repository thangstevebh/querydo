//! Edits of documents from the main window: the commands that save them, read before they are sent,
//! and the question before documents with edits go.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::*;
use qd_engine::DocumentSavePlan;
use qd_store::{ConnectionId, Environment, SavedConnection, TabId};
use rust_i18n::t;

use super::{Ask, MainWindow, OpenTab, Pending, Reconnect};
use crate::connection_dialog::Kind;
use crate::dialog::{self, Confirm, Dismiss};
use crate::documents_tab::{self, DocumentsView, Review, SaveEnded};
use crate::edit;
use crate::edit::documents as edits;
use crate::environments;
use crate::ui::button::Look;
use crate::ui::{self, Tone};

impl MainWindow {
    pub(super) fn documents_of(&self, id: TabId, cx: &App) -> Option<Entity<DocumentsView>> {
        let mut views = self.tabs.iter().filter_map(OpenTab::documents);
        views.find(|view| view.read(cx).id() == id).cloned()
    }

    pub(super) fn saved_of(
        &self,
        view: &Entity<DocumentsView>,
        cx: &App,
    ) -> Option<SavedConnection> {
        let id = view.read(cx).connection();
        self.sidebar.read(cx).connection(id).cloned()
    }

    pub(super) fn name_of(&self, id: ConnectionId, cx: &App) -> String {
        match self.sidebar.read(cx).connection(id) {
            Some(saved) => saved.name.clone(),
            None => self.deleted.get(&id).cloned().unwrap_or_default(),
        }
    }

    /// Tabs of documents with edits not saved.
    pub(super) fn documents_with_edits(&self, cx: &App) -> Vec<Entity<DocumentsView>> {
        let views = self.tabs.iter().filter_map(OpenTab::documents);
        views
            .filter(|view| view.read(cx).has_edits(cx))
            .cloned()
            .collect()
    }

    pub(super) fn watch_edits(
        view: &Entity<DocumentsView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> [Subscription; 2] {
        [
            cx.subscribe_in(view, window, |this, view, SaveEnded(saved), window, cx| {
                this.documents_saved(view, *saved, window, cx)
            }),
            cx.subscribe_in(
                view,
                window,
                |this, view, _: &documents_tab::Connected, window, cx| {
                    let ix = this.position(view.read(cx).id(), cx);
                    if let Some(ix) = ix.filter(|_| !this.dialog_open()) {
                        this.activate(ix, window, cx);
                        this.review_edits(window, cx);
                    }
                },
            ),
        ]
    }

    /// What waited for the save goes on once nothing is left to save, else it is as if it had not
    /// been asked.
    fn documents_saved(
        &mut self,
        view: &Entity<DocumentsView>,
        saved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = view.read(cx).id();
        let Some((_, then)) = self.after_save.take_if(|(waiting, _)| *waiting == id) else {
            return;
        };
        if saved {
            return self.go_on(id, then, window, cx);
        }
        self.keep_documents(id, cx);
    }

    /// The documents of a tab stay, with their sort, and so does the tab.
    pub(super) fn keep_documents(&mut self, id: TabId, cx: &mut Context<Self>) {
        if self.closing_now == Some(id) {
            self.stop_closing();
        }
        if let Some(view) = self.documents_of(id, cx) {
            view.update(cx, |view, cx| view.keep_order(cx));
        }
    }

    /// Read Again beside the reason a save was refused.
    pub(crate) fn read_row_again(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(view) = self.active_documents().cloned() {
            view.update(cx, |view, cx| view.read_row_again(row, cx));
        }
    }

    /// Check Again, after a save nobody knows the end of.
    pub(crate) fn check_save(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.active_documents().cloned() {
            view.update(cx, |view, cx| view.check_save(cx));
        }
    }

    /// Remove Key of a cell's menu.
    pub(crate) fn remove_key(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.active_documents().cloned() {
            view.update(cx, |view, cx| view.remove_key(cx));
        }
    }

    pub(super) fn review_documents(
        &mut self,
        view: &Entity<DocumentsView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let server = self.name_of(view.read(cx).connection(), cx);
        match view.update(cx, |view, cx| view.review(server, window, cx)) {
            Review::NoEdits => return false,
            Review::Refused => {}
            Review::NotConnected => self.connect_documents(view, window, cx),
            Review::Ready(plan) => {
                let texts: Vec<&str> = plan.commands().map(|(_, text)| text).collect();
                let ask = Ask::SaveDocuments {
                    tab: view.read(cx).id(),
                    text: texts.join("\n").into(),
                    plan,
                };
                self.ask(ask, window, cx);
            }
        }
        true
    }

    /// A save on a tab with no connection opens one first; after a Disconnect by hand it asks.
    fn connect_documents(
        &mut self,
        view: &Entity<DocumentsView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(saved) = self.saved_of(view, cx) else {
            return view.update(cx, |view, cx| view.cannot_save(cx));
        };
        let (id, connected) = (view.read(cx).id(), view.read(cx).is_connected());
        if !self.ask_reconnect(id, connected, &saved, Reconnect::Save, window, cx) {
            view.update(cx, |view, cx| view.connect_to_save(&saved, cx));
        }
    }

    /// Run N Commands, or Save to Production.
    pub(super) fn run_documents_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ask::SaveDocuments { tab, plan, .. }) = &self.asking else {
            return;
        };
        let (tab, plan) = (*tab, Arc::clone(plan));
        let after = self.after_save.take();
        self.close_dialogs(window, cx);
        self.after_save = after;
        let Some(view) = self.documents_of(tab, cx) else {
            self.after_save = None;
            return;
        };
        match self.saved_of(&view, cx) {
            Some(saved) => view.update(cx, |view, cx| view.save(plan, &saved, cx)),
            None => view.update(cx, |view, cx| view.cannot_save(cx)),
        }
    }

    /// Asks when `pending` would take documents with edits away; true when it asked, and `pending`
    /// waits for the answer.
    pub(super) fn ask_unsaved_documents(
        &mut self,
        view: &Entity<DocumentsView>,
        pending: Pending,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let rows = view.update(cx, |view, cx| view.edits_at_stake(window, cx));
        if rows == 0 {
            return false;
        }
        let read = view.read(cx);
        let table = read.name().to_string();
        let title = match rows {
            1 => t!("documents.unsaved_title_one", table = table),
            rows => t!("documents.unsaved_title", documents = rows, table = table),
        };
        let explanation = match pending {
            Pending::Close => t!("documents.unsaved_close"),
            _ => t!("documents.unsaved_again"),
        };
        let ask = Ask::Unsaved {
            tab: read.id(),
            then: pending,
            title: title.into(),
            explanation: explanation.into(),
            slot: 0,
            slots: Vec::new(),
        };
        self.ask(ask, window, cx);
        true
    }

    /// The commands as they will be sent, for the user who pressed Save to read. On Production
    /// this is the last stop: nothing written there waits for a Commit, so Enter is Cancel.
    pub(super) fn save_documents_dialog(
        &self,
        id: TabId,
        plan: &DocumentSavePlan,
        text: &SharedString,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = self.documents_of(id, cx);
        let saved = view.and_then(|view| self.saved_of(&view, cx));
        let place = saved.as_ref().map(|saved| saved.name.as_str());
        let production = saved
            .as_ref()
            .and_then(|saved| self.sidebar.read(cx).environment_of(saved))
            .filter(|environment| environment.is_production());
        let title: SharedString = edits::review_title(plan.collection()).into();
        let explanation = edits::review_explanation(plan, place.unwrap_or_default());
        let badge = production.map(|environment| {
            let Environment { label, color, .. } = environment;
            (label.clone().into(), environments::badge(label, *color, cx))
        });
        let count = plan.commands().len();
        let warned = |id, text: String| ui::message::plain(id, Tone::Warn, text.into(), cx);
        let no_transactions = (count > 1 && !plan.together()).then(|| {
            warned(
                "save-no-transactions",
                t!("documents.no_transactions").into(),
            )
        });
        let at_once = production.zip(saved.as_ref()).map(|(environment, saved)| {
            let text = t!(
                "documents.production",
                environment = environment.name,
                database = Kind::of(saved).name()
            );
            warned("save-production", text.into())
        });
        let cancel = ui::button::button("cancel", None, t!("dialog.cancel"), Look::Plain, cx)
            .on_click(cx.listener(|this, _, window, cx| this.close_dialogs(window, cx)));
        let label = match production {
            Some(environment) => {
                t!("documents.save_production", environment = environment.name).into()
            }
            None => edits::run_label(count),
        };
        let look = match production {
            Some(_) => Look::Danger,
            None => Look::Primary,
        };
        let run = ui::button::button("run-save", None, label, look, cx)
            .on_click(cx.listener(|this, _, window, cx| this.run_documents_save(window, cx)));
        let (cancel, run) = match production {
            Some(_) => (cancel.track_focus(&self.enter_focus), run),
            None => (cancel, run.track_focus(&self.enter_focus)),
        };
        let copy = ui::button::button(
            "copy-commands",
            Some(IconName::Copy),
            t!("result.copy"),
            Look::Plain,
            cx,
        )
        .on_click(cx.listener(|this, _, _, cx| this.copy_commands(cx)));
        dialog::panel("save-dialog", 720., cx)
            .max_h(dialog::max_height(window, cx))
            .key_context(dialog::CONTEXT)
            .track_focus(&self.dialog_focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close_dialogs(window, cx)))
            .test_support()
            .child(
                dialog::heading()
                    .child(title.clone())
                    .id("save-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(dialog::explanation_with(
                "save-explanation",
                &explanation,
                badge,
                cx,
            ))
            // The commands give way in a low window; what is said about them stays.
            .child(
                dialog::body()
                    .min_h_0()
                    .child(dialog::commands("save-commands", text.clone(), cx))
                    .children(no_transactions)
                    .children(at_once),
            )
            .child(
                dialog::footer(cx)
                    .child(copy)
                    .child(div().flex_1())
                    .child(cancel)
                    .child(run),
            )
            .focus_trap("save-dialog", &self.dialog_focus)
            .into_any_element()
    }

    /// Enter in that dialog.
    pub(super) fn confirm_documents_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ask::SaveDocuments { tab, .. }) = &self.asking else {
            return;
        };
        let saved = self
            .documents_of(*tab, cx)
            .and_then(|view| self.saved_of(&view, cx));
        let environment = saved
            .as_ref()
            .and_then(|saved| self.sidebar.read(cx).environment_of(saved));
        match environment.is_some_and(Environment::is_production) {
            true => self.close_dialogs(window, cx),
            false => self.run_documents_save(window, cx),
        }
    }

    fn copy_commands(&mut self, cx: &mut Context<Self>) {
        if let Some(Ask::SaveDocuments { text, .. }) = &self.asking {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        }
    }

    pub(super) fn quit_detail(rows: usize) -> String {
        match rows {
            1 => t!("documents.quit_row_one").into(),
            rows => t!("documents.quit_row", documents = rows).into(),
        }
    }

    /// What the edit commands of the grid act on, when that is a collection of documents.
    pub(super) fn with_edited(
        &mut self,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut DocumentsView, &mut Context<DocumentsView>),
    ) -> bool {
        let Some(view) = self.active_documents().cloned() else {
            return false;
        };
        view.update(cx, |view, cx| act(view, cx));
        true
    }
}

/// Whether the documents in front only read, for the status bar.
pub(super) fn only_reads(view: &DocumentsView, saved: Option<&SavedConnection>, cx: &App) -> bool {
    match view.edit_state(cx) {
        Some(edit::Editability::Documents(_)) => false,
        Some(edit::Editability::Checking) | None => {
            view.is_view() || saved.is_none_or(|saved| saved.config.read_only)
        }
        Some(_) => true,
    }
}
