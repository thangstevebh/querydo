//! Following the ids of a document from the main window: to the tab of the collection a key points
//! at, back again, and the question where a key points the first time.

use gpui_kit::*;
use qd_core::{CollectionName, IdFilter};
use qd_store::{ConnectionId, DocumentsPage, LinkedKey};
use rust_i18n::t;

use super::{MainWindow, OpenTab, Reconnect};
use crate::documents_tab::{Back, DocumentsView, Link};
use crate::link_dialog::{LinkAsk, LinkDialog, LinkEvent};
use crate::sidebar::Connections;
use crate::ui::Tone;

fn back_to(view: &Entity<DocumentsView>, cx: &App) -> Back {
    Back {
        tab: view.downgrade(),
        title: view.read(cx).name().collection.into(),
    }
}

impl MainWindow {
    /// `⌘↓` in a grid of documents, or the arrow of a cell: the documents its ids are of. A key the
    /// connection knows nothing of, or whose collection is gone, asks where it points.
    pub(crate) fn follow_id_at(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.active_documents().cloned() else {
            return;
        };
        let Ok(lead) = view.read(cx).lead(row, col, cx) else {
            return;
        };
        let from = Some(back_to(&view, cx));
        match lead.to {
            Some(Link {
                to, gone: false, ..
            }) => {
                let connection = view.read(cx).connection();
                self.follow_ids(connection, lead.key, lead.ids, &to, from, window, cx);
            }
            link => {
                let to = link.map(|link| link.to);
                self.ask_link(&view, lead.key, to, Some(lead.ids), from, window, cx);
            }
        }
    }

    /// The tab of `to` at Data, its FILTER the ids, with `←` back to `from`. A key that points at
    /// its own collection stays in its tab, and keeps the way back it had.
    #[allow(clippy::too_many_arguments)]
    fn follow_ids(
        &mut self,
        connection: ConnectionId,
        key: LinkedKey,
        ids: IdFilter,
        to: &CollectionName,
        from: Option<Back>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ix = self.documents_tab(connection, to, DocumentsPage::Data, window, cx);
        let Some(view) = self.tabs[ix].documents().cloned() else {
            return;
        };
        let back = from.filter(|back| back.tab.entity_id() != view.entity_id());
        view.update(cx, |view, cx| view.follow_here(key, ids, back, window, cx));
        self.activate(ix, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn ask_link(
        &mut self,
        view: &Entity<DocumentsView>,
        key: LinkedKey,
        to: Option<CollectionName>,
        ids: Option<IdFilter>,
        from: Option<Back>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let read = view.read(cx);
        let (id, connected) = (read.id(), read.is_connected());
        let Some(saved) = self.sidebar.read(cx).connection(read.connection()).cloned() else {
            return;
        };
        let ask = LinkAsk {
            view: view.clone(),
            saved: saved.clone(),
            key,
            to,
            ids,
            from,
        };
        match self.ask_reconnect(id, connected, &saved, Reconnect::Names, window, cx) {
            true => self.link_waiting = Some(ask),
            false => self.open_link_dialog(ask, window, cx),
        }
    }

    pub(super) fn open_link_dialog(
        &mut self,
        ask: LinkAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker = None;
        let dialog = cx.new(|cx| LinkDialog::new(ask, window, cx));
        let subscription =
            cx.subscribe_in(
                &dialog,
                window,
                |this, dialog, event, window, cx| match event {
                    LinkEvent::Closed => {
                        this.close_dialogs(window, cx);
                        this.focus_grid(window, cx);
                    }
                    LinkEvent::Listed(database, collections) => {
                        let id = dialog.read(cx).ask().saved.id;
                        this.sidebar.update(cx, |sidebar, cx| {
                            sidebar.collections_read(id, database, collections.clone(), cx)
                        });
                    }
                    LinkEvent::Linked(saved, to) => {
                        let ask = dialog.read(cx).ask().clone();
                        this.close_dialogs(window, cx);
                        this.sidebar
                            .update(cx, |sidebar, cx| sidebar.links_changed(saved, cx));
                        this.sync_links(cx);
                        match ask.ids {
                            Some(ids) => {
                                this.follow_ids(saved.id, ask.key, ids, to, ask.from, window, cx)
                            }
                            None => this.focus_grid(window, cx),
                        }
                    }
                },
            );
        self.link_dialog = Some((dialog, subscription));
        cx.notify();
    }

    /// Change… of the menu of a head.
    pub(crate) fn change_link(&mut self, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_documents().cloned() else {
            return;
        };
        let read = view.read(cx);
        let Ok(key) = read.linked_key(col, cx) else {
            return;
        };
        let link = read.links().iter().find(|link| link.path == key.path);
        let to = link.map(|link| link.to.clone());
        self.ask_link(&view, key, to, None, None, window, cx);
    }

    /// Remove Link of the menu of a head.
    pub(crate) fn remove_link(&mut self, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_grid(window, cx);
        let view = self.active_documents().map(|view| view.read(cx));
        let link = view.and_then(|view| Some((view.connection(), view.linked_key(col, cx).ok()?)));
        let store = cx.try_global::<Connections>().map(|it| it.0.clone());
        let (Some((id, key)), Some(store)) = (link, store) else {
            return;
        };
        let removed = cx
            .background_executor()
            .spawn(async move { store.set_link(id, &key, None) });
        cx.spawn(async move |this, cx| {
            let removed = removed.await;
            let _ = this.update(cx, |this, cx| match removed {
                Ok(saved) => {
                    this.sidebar
                        .update(cx, |sidebar, cx| sidebar.links_changed(&saved, cx));
                    this.sync_links(cx);
                }
                Err(error) => {
                    tracing::warn!("cannot remove a link: {error}");
                    this.status = Some((Tone::Err, t!("link.failed", reason = error).into()));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Change… in place of the grid, when the collection has none of the ids followed there.
    pub(crate) fn change_followed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open() {
            return;
        }
        let Some(view) = self.active_documents().cloned() else {
            return;
        };
        let read = view.read(cx);
        let Some((key, ids)) = read.followed_ids() else {
            return;
        };
        let (to, from) = (read.name(), read.back().cloned());
        self.ask_link(&view, key, Some(to), Some(ids), from, window, cx);
    }

    /// Each collection's tab knows the links of its connection that start there, and whether the
    /// server still has the collections they go to.
    pub(super) fn sync_links(&mut self, cx: &mut Context<Self>) {
        let views: Vec<_> = self
            .tabs
            .iter()
            .filter_map(OpenTab::documents)
            .cloned()
            .collect();
        for view in &views {
            let read = view.read(cx);
            let (connection, name) = (read.connection(), read.name());
            let saved = self.sidebar.read(cx).connection(connection);
            let links = saved.into_iter().flat_map(|saved| &saved.links);
            let links: Vec<Link> = links
                .filter(|link| link.key.collection == name)
                .map(|link| Link {
                    path: link.key.path.clone(),
                    to: link.to.clone(),
                    gone: self.is_gone(connection, &link.to, &views, cx),
                })
                .collect();
            if read.links() != links {
                view.update(cx, |view, cx| view.set_links(links, cx));
            }
        }
    }

    /// By the tab of the collection, which read it, else by the tree.
    fn is_gone(
        &self,
        connection: ConnectionId,
        name: &CollectionName,
        views: &[Entity<DocumentsView>],
        cx: &App,
    ) -> bool {
        let views = views.iter().map(|view| view.read(cx));
        let of_it = views.filter(|view| view.connection() == connection && view.name() == *name);
        // Another of that name may be there since one was dropped.
        let read = of_it.min_by_key(|view| view.outlives());
        let read = read.and_then(|view| view.is_gone());
        read.unwrap_or_else(|| self.sidebar.read(cx).lacks_collection(connection, name))
    }
}
