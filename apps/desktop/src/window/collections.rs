//! New Collection…, Drop Collection… and Drop View… of the tree: their dialogs, the commands they
//! come to, and what the tree and the tabs hear of the end. A command goes on when its dialog
//! closes, and a toast says what came of it.

use std::sync::Arc;

use gpui_kit::*;
use qd_core::{CollectionName, DocumentCollection};
use qd_engine::{
    AskedCollection, CollectionDropError, CollectionDropPlan, CollectionDropped, CollectionError,
    CollectionMade, DocumentsHandle,
};
use qd_store::{ConnectionId, SavedConnection};
use rust_i18n::t;

use super::{MainWindow, OpenTab};
use crate::bridge::{EngineBridge, heard};
use crate::connect::{self, Reader};
use crate::documents_tab::DocumentsView;
use crate::drop_collection_dialog::{
    DropCollectionAsk, DropCollectionDialog, DropCollectionDialogEvent, NotDropped,
};
use crate::history::{Recorder, Target};
use crate::new_collection_dialog::{
    NewCollectionAsk, NewCollectionDialog, NewCollectionDialogEvent, NotCreated,
};
use crate::tree::NodeKey;
use crate::ui::Tone;
use crate::ui::toast::Toast;

fn row_of(id: ConnectionId, name: &CollectionName) -> NodeKey {
    let (database, collection) = (&*name.database, &*name.collection);
    NodeKey::Documents(id, database.into(), collection.into())
}

/// The dialogs.
impl MainWindow {
    pub fn new_collection_dialog(&self) -> Option<&Entity<NewCollectionDialog>> {
        let open = self.new_collection_dialog.as_ref();
        open.map(|(dialog, _)| dialog)
    }

    pub fn drop_collection_dialog(&self) -> Option<&Entity<DropCollectionDialog>> {
        let open = self.drop_collection_dialog.as_ref();
        open.map(|(dialog, _)| dialog)
    }

    pub(super) fn ask_new_collection(
        &mut self,
        saved: &SavedConnection,
        database: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        self.picker = None;
        let environment = self.sidebar.read(cx).environment_of(saved);
        let ask = NewCollectionAsk {
            saved: saved.clone(),
            production: environment.filter(|it| it.is_production()).cloned(),
            database: database.to_owned(),
        };
        let dialog = cx.new(|cx| NewCollectionDialog::new(ask, window, cx));
        let saved = saved.clone();
        let row = NodeKey::Database(saved.id, database.into());
        let events =
            cx.subscribe_in(
                &dialog,
                window,
                move |this, dialog, event, window, cx| match event {
                    NewCollectionDialogEvent::Create(name) => {
                        this.create_collection(dialog, &saved, name.clone(), window, cx)
                    }
                    NewCollectionDialogEvent::Closed => this.back_to_tree(row.clone(), window, cx),
                },
            );
        self.new_collection_dialog = Some((dialog, events));
        cx.notify();
    }

    pub(super) fn ask_drop_collection(
        &mut self,
        saved: &SavedConnection,
        name: &CollectionName,
        collection: &DocumentCollection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open() {
            return;
        }
        self.picker = None;
        let environment = self.sidebar.read(cx).environment_of(saved);
        let production = environment.filter(|it| it.is_production()).cloned();
        let tabs = self.tabs_of(saved.id, name, cx);
        let unsaved = tabs
            .iter()
            .map(|view| view.update(cx, |view, cx| view.edits_at_stake(window, cx)));
        let ask = DropCollectionAsk {
            unsaved: unsaved.sum(),
            saved: saved.clone(),
            production,
            name: name.clone(),
            kind: collection.kind.clone(),
        };
        let connecting = self.connection_of_tree(saved, cx);
        let dialog = cx.new(|cx| DropCollectionDialog::new(ask, connecting, window, cx));
        let (saved, name) = (saved.clone(), name.clone());
        let events =
            cx.subscribe_in(
                &dialog,
                window,
                move |this, dialog, event, window, cx| match event {
                    DropCollectionDialogEvent::Drop(documents, plan, typed) => {
                        let agreed = (Arc::clone(plan), typed.clone());
                        this.drop_collection(dialog, &saved, documents, agreed, window, cx)
                    }
                    DropCollectionDialogEvent::Gone => this.collection_not_there(&saved, &name, cx),
                    DropCollectionDialogEvent::Closed => {
                        this.back_to_tree(row_of(saved.id, &name), window, cx)
                    }
                },
            );
        self.drop_collection_dialog = Some((dialog, events));
        cx.notify();
    }

    /// The menu was opened in the tree, and the keys go back there, to `row`.
    fn back_to_tree(&mut self, row: NodeKey, window: &mut Window, cx: &mut Context<Self>) {
        self.close_dialogs(window, cx);
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.reload_to(vec![row], cx));
        let focus = self.sidebar.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
    }

    /// That of the tree, else one opened now.
    fn connection_of_tree(
        &self,
        saved: &SavedConnection,
        cx: &mut Context<Self>,
    ) -> Task<Result<DocumentsHandle, SharedString>> {
        if let Some(documents) = self.sidebar.read(cx).documents_handle(saved.id) {
            return Task::ready(Ok(documents));
        }
        let opening = connect::open_reader(saved, cx);
        cx.spawn(async move |_, _| match opening.await {
            Ok((Reader::Documents(documents), _)) => Ok(documents),
            // The menu is of a database that keeps documents.
            Ok((Reader::Points(_), _)) => Err(t!("table.no_connection").into()),
            Err(failure) => Err(t!("connection.not_connected", reason = failure.reason).into()),
        })
    }

    fn tabs_of(
        &self,
        connection: ConnectionId,
        name: &CollectionName,
        cx: &App,
    ) -> Vec<Entity<DocumentsView>> {
        let views = self.tabs.iter().filter_map(OpenTab::documents);
        let of_it = views.filter(|view| {
            let view = view.read(cx);
            view.connection() == connection && view.name() == *name
        });
        of_it.cloned().collect()
    }

    /// × of the tab in front.
    pub(crate) fn close_front(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_close(self.active, window, cx);
    }
}

/// The commands.
impl MainWindow {
    fn create_collection(
        &mut self,
        dialog: &Entity<NewCollectionDialog>,
        saved: &SavedConnection,
        name: CollectionName,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let connecting = self.connection_of_tree(saved, cx);
        let recorder = Recorder::new(Target::of(saved), cx);
        let asked = AskedCollection {
            name: name.clone(),
            server: saved.name.clone(),
        };
        let (dialog, id) = (dialog.downgrade(), saved.id);
        cx.spawn_in(window, async move |this, cx| {
            let made = create(&this, connecting, asked, recorder, cx).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.collection_created(&dialog, id, &name, made, window, cx)
            });
        })
        .detach();
    }

    fn collection_created(
        &mut self,
        dialog: &WeakEntity<NewCollectionDialog>,
        id: ConnectionId,
        name: &CollectionName,
        made: Result<CollectionMade, NotCreated>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.new_collection_dialog().cloned();
        let open = open.filter(|open| open.downgrade() == *dialog);
        match (made, open) {
            (Ok(made), open) => {
                let row = row_of(id, name);
                if open.is_some() {
                    self.back_to_tree(row.clone(), window, cx);
                }
                let shows = open.is_some().then_some(row);
                self.sidebar.update(cx, |sidebar, cx| {
                    sidebar.collection_made(id, name, shows, cx)
                });
                self.toast(Toast::new(Tone::Ok, made.told()), cx);
            }
            (Err(why), open) => {
                // One of another program, or this one after all.
                if let NotCreated::Collection(error) = &why
                    && !matches!(error, CollectionError::Problem(_))
                {
                    self.sidebar
                        .update(cx, |sidebar, cx| sidebar.read_over(id, &name.database, cx));
                }
                match open {
                    Some(open) => open.update(cx, |dialog, cx| dialog.not_created(why, window, cx)),
                    None => self.toast(Toast::new(Tone::Err, why.text()), cx),
                }
            }
        }
    }

    fn drop_collection(
        &mut self,
        dialog: &Entity<DropCollectionDialog>,
        saved: &SavedConnection,
        documents: &DocumentsHandle,
        (plan, typed): (Arc<CollectionDropPlan>, Option<String>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dropping = documents.drop_collection(&plan, typed.as_deref());
        let end = cx.global::<EngineBridge>().spawn_to_the_end(dropping);
        let name = plan.collection().clone();
        if let Some(recorder) = Recorder::new(Target::of(saved), cx) {
            let end = heard(end.clone());
            let end = async move { Some(end.await?.map(|_| ())) };
            recorder.collection_dropped(name.clone(), plan.command().to_owned(), end);
        }
        let (dialog, saved) = (dialog.downgrade(), saved.clone());
        cx.spawn_in(window, async move |this, cx| {
            let stopped = || NotDropped::NotConnected(t!("connection.engine_stopped").into());
            let dropped = match heard(end).await {
                Some(end) => end.map_err(NotDropped::Collection),
                None => Err(stopped()),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.collection_dropped(&dialog, &saved, &name, dropped, window, cx)
            });
        })
        .detach();
    }

    fn collection_dropped(
        &mut self,
        dialog: &WeakEntity<DropCollectionDialog>,
        saved: &SavedConnection,
        name: &CollectionName,
        dropped: Result<CollectionDropped, NotDropped>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.drop_collection_dialog().cloned();
        let open = open.filter(|open| open.downgrade() == *dialog);
        match (dropped, open) {
            (Ok(dropped), open) => {
                for view in self.tabs_of(saved.id, name, cx) {
                    view.update(cx, |view, cx| view.collection_dropped(cx));
                }
                if open.is_some() {
                    let database = NodeKey::Database(saved.id, name.database.as_str().into());
                    self.back_to_tree(database, window, cx);
                }
                self.sidebar.update(cx, |sidebar, cx| {
                    sidebar.collection_dropped(saved.id, name, cx)
                });
                self.toast(Toast::new(Tone::Ok, dropped.told()), cx);
            }
            (Err(why), open) => {
                match &why {
                    why if why.is_gone() => self.collection_not_there(saved, name, cx),
                    NotDropped::Collection(
                        CollectionDropError::Replaced(_)
                        | CollectionDropError::Refused { .. }
                        | CollectionDropError::NotKnown { .. },
                    ) => self.sidebar.update(cx, |sidebar, cx| {
                        sidebar.read_over(saved.id, &name.database, cx)
                    }),
                    _ => {}
                }
                match open {
                    Some(open) => {
                        open.update(cx, |dialog, cx| dialog.not_dropped(&why, window, cx))
                    }
                    None => self.toast(Toast::new(Tone::Err, why.text()), cx),
                }
            }
        }
    }

    /// Another program dropped it since the tree read its name.
    fn collection_not_there(
        &mut self,
        saved: &SavedConnection,
        name: &CollectionName,
        cx: &mut Context<Self>,
    ) {
        for view in self.tabs_of(saved.id, name, cx) {
            view.update(cx, |view, cx| view.collection_not_found(&saved.name, cx));
        }
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.collection_dropped(saved.id, name, cx)
        });
    }
}

async fn create(
    this: &WeakEntity<MainWindow>,
    connecting: Task<Result<DocumentsHandle, SharedString>>,
    asked: AskedCollection,
    recorder: Option<Recorder>,
    cx: &mut AsyncWindowContext,
) -> Result<CollectionMade, NotCreated> {
    let stopped = || NotCreated::NotConnected(t!("connection.engine_stopped").into());
    let documents = connecting.await.map_err(NotCreated::NotConnected)?;
    let plan = documents.prepare_collection(asked);
    let plan = plan.map_err(NotCreated::Collection)?;
    let creating = documents.create_collection(&plan);
    let end = this.update(cx, |_, cx| {
        cx.global::<EngineBridge>().spawn_to_the_end(creating)
    });
    let end = end.map_err(|_| stopped())?;
    if let Some(recorder) = recorder {
        let end = heard(end.clone());
        let end = async move { Some(end.await?.map(|_| ())) };
        let name = plan.collection().clone();
        recorder.collection_made(name, plan.command().to_owned(), end);
    }
    let made = heard(end).await.ok_or_else(stopped)?;
    made.map_err(NotCreated::Collection)
}
