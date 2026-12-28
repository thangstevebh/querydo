//! The indexes of a collection of documents from the main window: Create Index… and Drop Index… of
//! Properties and of the tree, their dialogs, and what is said of an index where Properties of its
//! collection is not in view.

use gpui_kit::assets::IconName;
use gpui_kit::*;
use qd_core::{CollectionName, DocumentCollection, DocumentIndex};
use qd_engine::IndexRun;
use qd_store::{ConnectionId, DocumentsPage};
use rust_i18n::t;

use super::{MainWindow, Reconnect};
use crate::documents_tab::{DocumentsView, IndexEnded, IndexesRead, index_made};
use crate::drop_index_dialog::{DropIndexAsk, DropIndexDialog, DropIndexDialogEvent};
use crate::index_dialog::{IndexAsk, IndexDialog, IndexDialogEvent};
use crate::shortcuts;
use crate::theme::tokens;
use crate::ui::button::Look;
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::toast::Toast;
use crate::ui::tooltip::Tooltip;
use crate::ui::{self, Tone};

const MENU_WIDTH: f32 = 200.;

/// The menu of an index in Properties.
pub(super) struct IndexMenu {
    position: Point<Pixels>,
    index: String,
    state: Entity<MenuState>,
}

/// Asking for a change of the indexes, and agreeing to it.
impl MainWindow {
    fn at_indexes(&self, cx: &App) -> Option<&Entity<DocumentsView>> {
        let view = self.active_documents()?;
        let read = view.read(cx);
        (read.page() == DocumentsPage::Properties && !read.is_deleted()).then_some(view)
    }

    /// Why an index can't be created here, or this one not dropped; `None` when that can be done.
    fn index_off(
        &self,
        view: &Entity<DocumentsView>,
        drops: Option<&str>,
        cx: &App,
    ) -> Option<SharedString> {
        let saved = self.saved_of(view, cx);
        let read_only = saved.is_none_or(|saved| saved.config.read_only);
        let view = view.read(cx);
        match drops {
            None => view.indexes_off(read_only),
            Some(index) => view.drop_index_off(index, read_only),
        }
    }

    /// In the head of the indexes.
    pub(super) fn create_index_button(
        &self,
        view: &Entity<DocumentsView>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if view.read(cx).is_deleted() {
            return None;
        }
        let off = self.index_off(view, None, cx);
        let button = ui::button::small_button(
            "create-index",
            Some(IconName::Plus),
            t!("indexes.create"),
            Look::Plain,
            tokens(cx).panel,
            cx,
        )
        .on_click(cx.listener(|this, _, window, cx| this.ask_index(None, window, cx)));
        let button = ui::button::off(button, off.is_some());
        Some(match off {
            Some(why) => {
                let tip = Tooltip::new("create-index-tooltip", why);
                ui::tooltip::around("create-index-tip", button, tip).into_any_element()
            }
            None => button.into_any_element(),
        })
    }

    /// Create Index…, or Drop Index… of `drops`, in the tab in front.
    fn ask_index(
        &mut self,
        drops: Option<DocumentIndex>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let Some(view) = self.at_indexes(cx).cloned() else {
            return;
        };
        let Some(saved) = self.saved_of(&view, cx) else {
            return;
        };
        let name = drops.as_ref().map(|index| index.name.as_str());
        if let Some(why) = self.index_off(&view, name, cx) {
            self.status = Some((Tone::Err, why));
            return cx.notify();
        }
        let (id, connected) = (view.read(cx).id(), view.read(cx).is_connected());
        let then = Reconnect::Index {
            drops: drops.is_some(),
        };
        if self.ask_reconnect(id, connected, &saved, then, window, cx) {
            self.index_waiting = drops;
            return;
        }
        self.picker = None;
        self.index_menu = None;
        let environment = self.sidebar.read(cx).environment_of(&saved);
        let production = environment.filter(|it| it.is_production()).cloned();
        match drops {
            None => {
                let ask = IndexAsk {
                    view,
                    saved,
                    production,
                };
                let dialog = cx.new(|cx| IndexDialog::new(ask, window, cx));
                let events =
                    cx.subscribe_in(&dialog, window, |this, _, event, window, cx| match event {
                        IndexDialogEvent::Started | IndexDialogEvent::Closed => {
                            this.close_dialogs(window, cx);
                            this.focus_grid(window, cx);
                        }
                    });
                self.index_dialog = Some((dialog, events));
            }
            Some(index) => {
                let ask = DropIndexAsk {
                    view,
                    saved,
                    production,
                    index,
                };
                let dialog = cx.new(|cx| DropIndexDialog::new(ask, window, cx));
                let events =
                    cx.subscribe_in(&dialog, window, |this, _, event, window, cx| match event {
                        DropIndexDialogEvent::Started | DropIndexDialogEvent::Closed => {
                            this.close_dialogs(window, cx);
                            this.focus_grid(window, cx);
                        }
                    });
                self.drop_index_dialog = Some((dialog, events));
            }
        }
        cx.notify();
    }

    /// The dialogs, while they are open.
    pub fn index_dialog(&self) -> Option<&Entity<IndexDialog>> {
        self.index_dialog.as_ref().map(|(dialog, _)| dialog)
    }

    pub fn drop_index_dialog(&self) -> Option<&Entity<DropIndexDialog>> {
        self.drop_index_dialog.as_ref().map(|(dialog, _)| dialog)
    }

    /// Connect, of the question before that.
    pub(super) fn index_reconnected(
        &mut self,
        drops: bool,
        waiting: Option<DocumentIndex>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if waiting.is_some() == drops {
            self.ask_index(waiting, window, cx);
        }
    }

    /// Create Index… and Drop Index… of the tree: Properties of the collection comes to the front,
    /// where what becomes of it shows, with the dialog over it.
    pub(super) fn ask_index_of(
        &mut self,
        connection: ConnectionId,
        name: &CollectionName,
        collection: &DocumentCollection,
        drops: Option<DocumentIndex>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        let page = DocumentsPage::Properties;
        let ix = self.documents_tab(connection, name, page, window, cx);
        if let Some(view) = self.tabs[ix].documents() {
            view.update(cx, |view, cx| {
                view.know_collection(collection.clone());
                view.show_properties(window, cx);
            });
        }
        self.activate(ix, window, cx);
        self.ask_index(drops, window, cx);
    }
}

/// The menu of an index.
impl MainWindow {
    /// A right-click in the list of indexes. The grid knows on which row after the window hears the
    /// click, so the menu opens after it.
    pub(crate) fn open_index_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.defer_in(window, move |this, window, cx| {
            if this.dialog_open() {
                return;
            }
            let Some(view) = this.at_indexes(cx).cloned() else {
                return;
            };
            let Some(index) = view.update(cx, DocumentsView::pick_right_clicked) else {
                return;
            };
            this.picker = None;
            // `⌘C` after the menu is for the name picked.
            this.focus_grid(window, cx);
            let state = ui::menu::open(2, None, window, cx);
            this.index_menu = Some(IndexMenu {
                position,
                index,
                state,
            });
            cx.notify();
        });
    }

    fn close_index_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.index_menu.take() {
            ui::menu::restore_focus(&menu.state, window, cx);
            cx.notify();
        }
    }

    pub(super) fn index_menu(
        &self,
        view: &Entity<DocumentsView>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let IndexMenu {
            position,
            index,
            state,
        } = self.index_menu.as_ref()?;
        let close = ui::listen(cx, |this: &mut Self, window, cx| {
            this.close_index_menu(window, cx)
        });
        let name = index.clone();
        let copy = MenuItem::new("index-menu-copy", t!("menu.copy_name"))
            .icon(IconName::Copy)
            .keys(shortcuts::label("cmd-c"))
            .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                this.close_index_menu(window, cx);
                cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                this.toast(Toast::new(Tone::Ok, t!("toast.copied_name")), cx);
            }));
        let named = view.read(cx).index_named(index).cloned();
        let off = self.index_off(view, Some(index), cx);
        let drop = MenuItem::new("index-menu-drop", t!("indexes.drop"))
            .icon(IconName::Trash)
            .danger(true)
            .rule_before(true)
            .disabled(off.is_some() || named.is_none())
            .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                this.close_index_menu(window, cx);
                this.ask_index(named.clone(), window, cx);
            }));
        let drop = match off {
            Some(why) => drop.detail(why),
            None => drop,
        };
        let menu = Menu::new("index-menu", state, MENU_WIDTH, close)
            .item(copy)
            .item(drop);
        Some(ui::menu::at(*position, menu).into_any_element())
    }
}

/// Where Properties of the collection is not in view.
impl MainWindow {
    pub(super) fn watch_indexes(
        view: &Entity<DocumentsView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> [Subscription; 2] {
        [
            cx.subscribe_in(view, window, |this, view, event: &IndexEnded, _, cx| {
                this.index_ended(view, event, cx)
            }),
            cx.subscribe(view, |this, view, _: &IndexesRead, cx| {
                let read = view.read(cx);
                let Some(indexes) = read.indexes_known().map(<[_]>::to_vec) else {
                    return;
                };
                let (id, name) = (read.connection(), read.name());
                this.sidebar.update(cx, |sidebar, cx| {
                    sidebar.indexes_read(id, &name, indexes, cx)
                });
            }),
        ]
    }

    /// What became of an index, unless its line is in view.
    fn index_ended(
        &mut self,
        view: &Entity<DocumentsView>,
        IndexEnded(tone, text): &IndexEnded,
        cx: &mut Context<Self>,
    ) {
        let read = view.read(cx);
        let (id, page) = (read.id(), read.page());
        let in_front = self.active_documents() == Some(view);
        if in_front && page == DocumentsPage::Properties {
            return;
        }
        let label = match in_front {
            true => t!("menu.open_properties"),
            false => t!("toast.show_tab"),
        };
        let show = ui::listen(cx, move |this: &mut Self, window, cx| {
            if this.dialog_open() {
                return;
            }
            let Some(ix) = this.position(id, cx) else {
                return;
            };
            if let Some(view) = this.tabs[ix].documents() {
                view.update(cx, |view, cx| view.show_properties(window, cx));
            }
            this.activate(ix, window, cx);
        });
        let toast = Toast::new(*tone, text.clone()).action(label, show);
        self.toast(toast, cx);
    }

    /// The tab of these runs closed: the server goes on with them, unless the user says otherwise.
    pub(super) fn tell_goes_on(
        &self,
        name: &CollectionName,
        runs: Vec<(String, IndexRun)>,
        cx: &mut Context<Self>,
    ) {
        let text = match runs.as_slice() {
            [] => return,
            [(index, _)] => t!("indexes.goes_on", index = index, name = name),
            more => t!("indexes.goes_on_several", count = more.len(), name = name),
        };
        let stop = ui::listen(cx, move |_: &mut Self, _, cx| {
            for (_, run) in &runs {
                run.stop();
                let run = run.clone();
                cx.spawn(async move |this, cx| {
                    let end = run.end().await;
                    let (tone, text) = match &end {
                        Ok(end) => index_made(end),
                        Err(error) => (Tone::Err, error.to_string().into()),
                    };
                    let _ = this.update(cx, |this, cx| this.toast(Toast::new(tone, text), cx));
                })
                .detach();
            }
        });
        let toast = Toast::new(Tone::Info, text).action(t!("indexes.stop_building"), stop);
        self.toast(toast, cx);
    }
}
