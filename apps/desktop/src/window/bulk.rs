//! Changing many documents from the main window: Change All… beside the FILTER field and in the Edit
//! menu, the dialog where the user agrees to it, going on with a run that stopped, and the questions
//! before a run is left alone.

use std::time::Instant;

use gpui_kit::assets::IconName;
use gpui_kit::*;
use qd_engine::{BulkRun, BulkWay, Verb};
use qd_store::{DocumentsPage, Environment, TabId};
use rust_i18n::t;

use super::{Ask, CLOSE_SESSIONS_WITHIN, MainWindow, OpenTab, Reconnect};
use crate::bridge::EngineBridge;
use crate::bulk_dialog::{BulkAsk, BulkDialog, BulkDialogEvent};
use crate::dialog;
use crate::documents_tab::{Changing, DocumentsView, documents_said};
use crate::result::count;
use crate::theme::tokens;
use crate::ui::button::Look;
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::tooltip::Tooltip;
use crate::ui::{self, Size, Tone};

const MENU_WIDTH: f32 = 240.;

/// What waits for "Connect to …?".
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BulkStep {
    Ask { deletes: bool },
    Continue,
    Check,
}

impl BulkStep {
    /// Of the connection named `name`: why it asks, and the button.
    pub fn reconnects(self, name: &str) -> (String, String) {
        let (text, button) = match self {
            Self::Ask { .. } => (
                t!("reconnect.bulk", name = name),
                t!("reconnect.connect_names"),
            ),
            Self::Continue => (
                t!("reconnect.bulk_continue", name = name),
                t!("reconnect.connect_continue"),
            ),
            Self::Check => (
                t!("reconnect.bulk_check", name = name),
                t!("reconnect.connect_check"),
            ),
        };
        (text.into(), button.into())
    }
}

/// Asking for a change, and agreeing to it.
impl MainWindow {
    /// The documents in front that the filter beside the button is of.
    fn at_data(&self, cx: &App) -> Option<&Entity<DocumentsView>> {
        let view = self.active_documents()?;
        let read = view.read(cx);
        (read.page() == DocumentsPage::Data && !read.is_deleted()).then_some(view)
    }

    /// Why the documents in front can't be changed all at once; `None` when they can.
    fn change_all_off(&self, view: &Entity<DocumentsView>, cx: &App) -> Option<SharedString> {
        let saved = self.saved_of(view, cx);
        let read_only = saved.is_none_or(|saved| saved.config.read_only);
        view.read(cx).bulk_off(read_only, cx)
    }

    pub(super) fn can_change_all(&self, cx: &App) -> bool {
        let view = self.at_data(cx);
        view.is_some_and(|view| self.change_all_off(view, cx).is_none())
    }

    /// The items of the menus speak of the documents that match.
    pub(super) fn changes_matching(&self, cx: &App) -> bool {
        let view = self.at_data(cx);
        view.is_some_and(|view| !view.read(cx).changes_all())
    }

    /// After the FILTER field: its menu is about what that field found.
    pub(super) fn change_all_button(
        &self,
        view: &Entity<DocumentsView>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if view.read(cx).is_deleted() {
            return None;
        }
        let off = self.change_all_off(view, cx);
        let open = self.bulk_menu.as_ref().filter(|_| off.is_none());
        let label = t!("bulk.change_all");
        let button = ui::picker::picker(
            "change-all",
            Size::Regular,
            open.is_some(),
            tokens(cx).panel,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.open_bulk_menu(window, cx)
            }),
            cx,
        )
        .accessibility_label(label.clone())
        .child(label)
        .child(ui::picker::chevron(cx));
        let button = ui::button::off(button, off.is_some());
        let button = match off {
            Some(why) => {
                let tip = Tooltip::new("change-all-tooltip", why);
                ui::tooltip::around("change-all-tip", button, tip).into_any_element()
            }
            None => button.into_any_element(),
        };
        let menu = open.cloned().map(|state| self.bulk_menu(&state, view, cx));
        let menu = menu.map(|menu| ui::menu::below(menu, true));
        let place = div().relative().flex_none().child(button).children(menu);
        Some(place.into_any_element())
    }

    fn open_bulk_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        if self.bulk_menu.is_some() {
            return self.close_bulk_menu(window, cx);
        }
        self.picker = None;
        self.bulk_menu = Some(ui::menu::open(2, None, window, cx));
        cx.notify();
    }

    fn close_bulk_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.bulk_menu.take() {
            ui::menu::restore_focus(&state, window, cx);
            cx.notify();
        }
    }

    fn bulk_menu(
        &self,
        state: &Entity<MenuState>,
        view: &Entity<DocumentsView>,
        cx: &mut Context<Self>,
    ) -> Menu {
        let (update, delete) = match view.read(cx).changes_all() {
            true => (t!("bulk.update_all"), t!("bulk.delete_all")),
            false => (t!("bulk.update_matching"), t!("bulk.delete_matching")),
        };
        let choose = |deletes| {
            ui::listen(cx, move |this: &mut Self, window, cx| {
                this.close_bulk_menu(window, cx);
                this.ask_change_all(deletes, window, cx)
            })
        };
        let close = ui::listen(cx, |this: &mut Self, window, cx| {
            this.close_bulk_menu(window, cx)
        });
        let update = MenuItem::new("change-all-update", update).icon(IconName::Pencil);
        let delete = MenuItem::new("change-all-delete", delete)
            .icon(IconName::Trash)
            .danger(true);
        Menu::new("change-all-menu", state, MENU_WIDTH, close)
            .item(update.on_choose(choose(false)))
            .item(delete.on_choose(choose(true)))
    }

    /// Update All… and Delete All…, of either menu.
    pub(super) fn ask_change_all(
        &mut self,
        deletes: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let Some(view) = self.at_data(cx).cloned() else {
            return;
        };
        let Some(saved) = self.saved_of(&view, cx) else {
            return;
        };
        if self.change_all_off(&view, cx).is_some() {
            return;
        }
        let (id, connected) = (view.read(cx).id(), view.read(cx).is_connected());
        let then = Reconnect::Bulk(BulkStep::Ask { deletes });
        if self.ask_reconnect(id, connected, &saved, then, window, cx) {
            return;
        }
        let environment = self.sidebar.read(cx).environment_of(&saved);
        let production = environment.filter(|it| it.is_production()).cloned();
        self.open_bulk_dialog(view, saved, deletes, production, window, cx);
    }

    fn open_bulk_dialog(
        &mut self,
        view: Entity<DocumentsView>,
        saved: qd_store::SavedConnection,
        deletes: bool,
        production: Option<Environment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker = None;
        let ask = BulkAsk {
            view,
            saved,
            deletes,
            production,
        };
        let Some(dialog) = BulkDialog::open(ask, window, cx) else {
            return;
        };
        let events = cx.subscribe_in(&dialog, window, |this, _, event, window, cx| match event {
            BulkDialogEvent::Started | BulkDialogEvent::Closed => {
                this.close_dialogs(window, cx);
                this.focus_grid(window, cx);
            }
        });
        self.bulk_dialog = Some((dialog, events));
        cx.notify();
    }

    /// The dialog, while it is open.
    pub fn bulk_dialog(&self) -> Option<&Entity<BulkDialog>> {
        self.bulk_dialog.as_ref().map(|(dialog, _)| dialog)
    }

    pub(crate) fn continue_bulk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.go_on_with_bulk(BulkStep::Continue, window, cx);
    }

    pub(crate) fn check_bulk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.go_on_with_bulk(BulkStep::Check, window, cx);
    }

    fn go_on_with_bulk(&mut self, step: BulkStep, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let Some(view) = self.at_data(cx).cloned() else {
            return;
        };
        let Some(saved) = self.saved_of(&view, cx) else {
            return;
        };
        // It may have been made read-only since the run stopped.
        if step == BulkStep::Continue && saved.config.read_only {
            self.status = Some((Tone::Err, t!("bulk.read_only").into()));
            return cx.notify();
        }
        let (id, connected) = (view.read(cx).id(), view.read(cx).is_connected());
        if self.ask_reconnect(id, connected, &saved, Reconnect::Bulk(step), window, cx) {
            return;
        }
        view.update(cx, |view, cx| match step {
            BulkStep::Check => view.check_bulk(cx),
            _ => view.continue_bulk(cx),
        });
    }

    /// Connect, of the question before that.
    pub(super) fn bulk_reconnected(
        &mut self,
        step: BulkStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match step {
            BulkStep::Ask { deletes } => self.ask_change_all(deletes, window, cx),
            step => self.go_on_with_bulk(step, window, cx),
        }
    }
}

/// Leaving a run alone.
impl MainWindow {
    /// The tabs whose documents are being changed.
    pub(super) fn documents_changing(&self, cx: &App) -> Vec<Entity<DocumentsView>> {
        let views = self.tabs.iter().filter_map(OpenTab::documents);
        views
            .filter(|view| view.read(cx).changing().is_some())
            .cloned()
            .collect()
    }

    /// × of a tab whose documents are being changed; true when it asked.
    pub(super) fn ask_stop_bulk(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let view = self.tabs[ix].documents().cloned();
        let Some(view) = view.filter(|view| view.read(cx).changing().is_some()) else {
            return false;
        };
        self.activate(ix, window, cx);
        self.ask(Ask::StopBulk(view.read(cx).id()), window, cx);
        true
    }

    /// Stop and Close.
    pub(super) fn stop_and_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ask = self.asking.take_if(|ask| matches!(ask, Ask::StopBulk(_)));
        if let Some(Ask::StopBulk(id)) = ask {
            self.close_dialogs(window, cx);
            self.close_tab(id, window, cx);
        }
    }

    /// A run ended: a question whether to stop it is about nothing any more.
    pub(super) fn bulk_ended(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.asking, Some(Ask::StopBulk(tab)) if tab == id) {
            self.cancel_question(window, cx);
        }
        self.settle_quit(window, cx);
    }

    /// Quitting: every run stops, and is waited for as long as one may take to stop, so that the
    /// history has what each came to.
    pub(super) fn stop_bulk_runs(&self, cx: &mut Context<Self>) {
        let views = self.tabs.iter().filter_map(OpenTab::documents);
        let stopped = views.filter_map(|view| view.update(cx, |view, _| view.stop_bulk()));
        let runs: Vec<BulkRun> = stopped.collect();
        if runs.is_empty() {
            return;
        }
        let deadline = Instant::now() + CLOSE_SESSIONS_WITHIN;
        let runtime = cx.global::<EngineBridge>().runtime();
        runtime.block_on(async move {
            let ends = async move {
                for run in runs {
                    let _ = run.end().await;
                }
            };
            let _ = tokio::time::timeout_at(deadline.into(), ends).await;
        });
    }

    /// The parts of the question before a tab with a run closes: title, explanation, what it is
    /// about, buttons.
    pub(super) fn stop_bulk_dialog(
        &self,
        id: TabId,
        cx: &mut Context<Self>,
    ) -> (SharedString, SharedString, AnyElement, Div) {
        let view = self.documents_of(id, cx);
        let changing = view.as_ref().and_then(|view| view.read(cx).changing());
        let tab = view.as_ref().map(|view| view.read(cx).name().collection);
        let tab = tab.unwrap_or_default();
        let title = match changing.as_ref().map(|it| it.verb) {
            Some(Verb::Delete) => t!("bulk.close_delete", tab = tab),
            _ => t!("bulk.close_update", tab = tab),
        };
        let explanation = changing.as_ref().map(stops).unwrap_or_default();
        let row = view
            .as_ref()
            .zip(changing.as_ref())
            .map(|(view, changing)| {
                let place = self.changing_place(view, cx);
                let done = far(changing);
                (
                    verb_said(changing.verb).into(),
                    format!("{place} · {done}").into(),
                )
            });
        let facts = dialog::facts("stop-bulk-run", row.into_iter().collect(), cx);
        let stop = ui::button::button("stop-bulk", None, t!("bulk.stop_close"), Look::Danger, cx)
            .on_click(cx.listener(|this, _, window, cx| this.stop_and_close(window, cx)));
        let cancel = ui::button::button("cancel", None, t!("dialog.cancel"), Look::Primary, cx)
            .track_focus(&self.enter_focus)
            .on_click(cx.listener(|this, _, window, cx| this.close_dialogs(window, cx)));
        let footer = dialog::footer(cx)
            .child(div().flex_1())
            .child(stop)
            .child(cancel);
        (title.into(), explanation.into(), facts, footer)
    }

    /// `shop.orders on shop-dev`.
    pub(super) fn changing_place(&self, view: &Entity<DocumentsView>, cx: &App) -> String {
        let read = view.read(cx);
        let connection = self.name_of(read.connection(), cx);
        t!(
            "bulk.row_place",
            name = read.name(),
            connection = connection
        )
        .into()
    }
}

pub(super) fn verb_said(verb: Verb) -> String {
    match verb {
        Verb::Update => t!("bulk.row_update").into(),
        Verb::Delete => t!("bulk.row_delete").into(),
    }
}

/// `132,000 of 428,572 documents`; all of them at once have no number that grows.
pub(super) fn far(changing: &Changing) -> String {
    let all = documents_said(changing.progress.of);
    match changing.way {
        BulkWay::Together => all,
        _ => {
            let done = count(changing.progress.done as usize);
            t!("bulk.row_done", done = done, all = all).into()
        }
    }
}

/// What a run leaves that is stopped now.
fn stops(changing: &Changing) -> String {
    match (changing.verb, changing.way) {
        (Verb::Update, BulkWay::Together) => t!("bulk.stops_update_together"),
        (Verb::Delete, BulkWay::Together) => t!("bulk.stops_delete_together"),
        (Verb::Update, _) => t!("bulk.stops_update"),
        (Verb::Delete, _) => t!("bulk.stops_delete"),
    }
    .into()
}

/// The title and the explanation of the question before quitting, about the runs under way.
pub(super) fn quit_changes(changing: &[Changing]) -> Option<(SharedString, SharedString)> {
    let (title, explanation) = match changing {
        [] => return None,
        [one] => match one.verb {
            Verb::Update => (t!("bulk.quit_update"), stops(one)),
            Verb::Delete => (t!("bulk.quit_delete"), stops(one)),
        },
        more => (
            t!("bulk.quit_several", count = more.len()),
            t!("bulk.stops_several").into(),
        ),
    };
    Some((title.into(), explanation.into()))
}
