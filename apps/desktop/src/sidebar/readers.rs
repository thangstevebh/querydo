//! The connection the tree reads a database without SQL over: one for the tree, apart from those of
//! the tabs. It opens the first time a node needs it; each part is read when its node opens.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::*;
use qd_core::{
    CollectionInfo, CollectionKind, CollectionName, DocumentCollection, DocumentIndex, Error,
};
use qd_engine::{DocumentTexts, DocumentsHandle, Load, PointsHandle};
use qd_store::{CollectionPage, ConnectionId, DocumentsPage, SavedConnection};
use rust_i18n::t;

use super::{Sidebar, SidebarEvent};
use crate::bridge::EngineBridge;
use crate::connect::{self, Reader};
use crate::documents_tab::index_off;
use crate::tree::{Collections, Databases, NodeKey, Phase, Want};

pub(super) struct ReadTree {
    pub phase: Phase,
    /// Of a database that keeps points.
    pub collections: Collections,
    /// Of one that keeps documents.
    pub databases: Databases,
    /// The database the settings name opens after the first read of their names.
    open_default: bool,
    reader: Option<Reader>,
    connecting: Option<Task<()>>,
    reading: HashMap<Want, Task<()>>,
}

impl Default for ReadTree {
    fn default() -> Self {
        Self {
            phase: Phase::Closed,
            collections: Collections::default(),
            databases: Databases::default(),
            open_default: true,
            reader: None,
            connecting: None,
            reading: HashMap::new(),
        }
    }
}

impl ReadTree {
    pub fn is_connected(&self) -> bool {
        self.reader.is_some()
    }
}

impl Sidebar {
    /// Whether a query can run there; an unknown connection may.
    pub(crate) fn takes_sql(&self, id: ConnectionId) -> bool {
        self.connection(id)
            .is_none_or(|saved| saved.config.kind.sql().is_some())
    }

    /// Reads a part an open node shows, connecting first when needed. The wants of a tree still
    /// connecting come again once it is open.
    pub(super) fn want_read(&mut self, id: ConnectionId, want: Want, cx: &mut Context<Self>) {
        let Some(saved) = self.connection(id).cloned() else {
            return;
        };
        let tree = self.readers.entry(id).or_default();
        match (&tree.phase, &tree.reader) {
            (Phase::Connecting | Phase::Failed(_), _) => {}
            (Phase::Open | Phase::Closed, Some(reader)) => {
                tree.reading
                    .entry(want.clone())
                    .or_insert_with(|| read(id, want, reader.clone(), cx));
            }
            (Phase::Open | Phase::Closed, None) => {
                tree.phase = Phase::Connecting;
                tree.connecting = Some(open(saved, cx));
            }
        }
    }

    fn reader_connected(
        &mut self,
        id: ConnectionId,
        result: Result<Reader, SharedString>,
        cx: &mut Context<Self>,
    ) {
        let Some(tree) = self.readers.get_mut(&id) else {
            return;
        };
        tree.connecting = None;
        match result {
            Ok(reader) => {
                tree.phase = Phase::Open;
                tree.reader = Some(reader);
            }
            Err(reason) => {
                let text = t!("connection.not_connected", reason = reason);
                tree.phase = Phase::Failed(text.as_ref().into());
            }
        }
        self.rebuild(cx);
    }

    fn part_read(&mut self, id: ConnectionId, want: Want, part: Part, cx: &mut Context<Self>) {
        let Some(tree) = self.readers.get_mut(&id) else {
            return;
        };
        let of_databases = matches!(part, Part::Databases(Ok(_)));
        if part.lost() {
            // The next read opens a new one: the driver opens its own again, but not SSH.
            tree.phase = Phase::Closed;
            tree.reading.clear();
            connect::close_readers(tree.reader.take(), cx);
        }
        tree.reading.remove(&want);
        match part {
            Part::Collections(names) => tree.collections.names = loaded(names),
            Part::Collection(name, info) => {
                tree.collections
                    .infos
                    .insert(name.to_string(), loaded(info));
            }
            Part::Databases(names) => {
                tree.databases.names = loaded(names);
                self.open_named_database(id);
            }
            Part::DocumentCollections(database, collections) => {
                let collections = loaded(collections);
                tree.databases
                    .collections
                    .insert(database.to_string(), collections);
            }
            Part::DocumentIndexes(name, indexes) => {
                tree.databases.indexes.insert(name, loaded(indexes));
            }
        }
        self.rebuild(cx);
        self.show_new();
        if of_databases {
            self.pick_what_is_left();
        }
    }

    fn open_named_database(&mut self, id: ConnectionId) {
        let named = self
            .connection(id)
            .and_then(|saved| saved.config.database.as_deref().map(Into::into));
        if let Some(tree) = self.readers.get_mut(&id)
            && tree.databases.names.loaded().is_some()
            && std::mem::take(&mut tree.open_default)
            && let Some(name) = named
        {
            self.open.insert(NodeKey::Database(id, name));
        }
    }

    /// Refresh and Retry: what was read goes, and is read again as far as it shows. A
    /// connection that failed to open tries again.
    pub(super) fn refresh_read(&mut self, id: ConnectionId, key: &NodeKey, cx: &mut Context<Self>) {
        if let Some(tree) = self.readers.get_mut(&id) {
            if let Some(name) = key.collection() {
                tree.reading.remove(&Want::Collection(name.clone()));
                tree.collections.infos.remove(&**name);
            } else if let Some((database, name)) = key.documents() {
                let want = Want::DocumentIndexes(database.clone(), name.clone());
                tree.reading.remove(&want);
                let name = CollectionName::new(&**database, &**name);
                tree.databases.indexes.remove(&name);
            } else if let Some(name) = key.database() {
                tree.reading.retain(|want, _| match want {
                    Want::DocumentCollections(database) | Want::DocumentIndexes(database, _) => {
                        database != name
                    }
                    _ => true,
                });
                tree.databases.forget(name);
            } else {
                tree.reading.clear();
                tree.collections = Collections::default();
                tree.databases = Databases::default();
            }
            if matches!(tree.phase, Phase::Failed(_)) {
                tree.phase = Phase::Closed;
            }
        }
        self.rebuild(cx);
    }

    /// The branch opens again after its connection failed: it is tried again.
    pub(super) fn retry_reader(&mut self, id: ConnectionId) {
        if let Some(tree) = self.readers.get_mut(&id)
            && matches!(tree.phase, Phase::Failed(_))
        {
            tree.phase = Phase::Closed;
        }
    }

    /// Those of the connections `gone` names close.
    pub(super) fn drop_readers(&mut self, gone: impl Fn(ConnectionId) -> bool, cx: &App) {
        let gone = self.readers.extract_if(|id, _| gone(*id));
        connect::close_readers(gone.filter_map(|(_, tree)| tree.reader), cx);
    }

    /// On quit, for the window to close them with the sessions.
    pub fn take_readers(&mut self) -> Vec<Reader> {
        self.readers
            .drain()
            .filter_map(|(_, tree)| tree.reader)
            .collect()
    }

    /// The collections of a database as a tab just read them. The tree takes them where it shows
    /// those it read earlier.
    pub fn collections_read(
        &mut self,
        id: ConnectionId,
        database: &str,
        collections: Vec<DocumentCollection>,
        cx: &mut Context<Self>,
    ) {
        let tree = self.readers.get_mut(&id);
        let known = tree.and_then(|tree| tree.databases.collections.get_mut(database));
        if let Some(known) = known.filter(|known| known.loaded().is_some()) {
            *known = Load::Loaded(Arc::new(collections));
            self.rebuild(cx);
        }
    }

    /// The connection the tree reads a database of documents over, while it has one.
    pub fn documents_handle(&self, id: ConnectionId) -> Option<DocumentsHandle> {
        match &self.readers.get(&id)?.reader {
            Some(Reader::Documents(documents)) => Some(documents.clone()),
            _ => None,
        }
    }

    /// The app made a collection. `shows`: its row, to come into view once it is read.
    pub fn collection_made(
        &mut self,
        id: ConnectionId,
        name: &CollectionName,
        shows: Option<NodeKey>,
        cx: &mut Context<Self>,
    ) {
        if shows.is_some() {
            self.open
                .insert(NodeKey::Database(id, name.database.as_str().into()));
        }
        self.shows = shows;
        self.read_over(id, &name.database, cx);
    }

    /// The server has no such collection any more: its row goes now, and what else changed with it
    /// is read.
    pub fn collection_dropped(
        &mut self,
        id: ConnectionId,
        name: &CollectionName,
        cx: &mut Context<Self>,
    ) {
        if let Some(tree) = self.readers.get_mut(&id) {
            tree.databases.lose(name);
        }
        let (database, collection): (Arc<str>, Arc<str>) = (
            name.database.as_str().into(),
            name.collection.as_str().into(),
        );
        let indexes = NodeKey::DocumentIndexes(id, database.clone(), collection.clone());
        self.open.remove(&indexes);
        self.open
            .remove(&NodeKey::Documents(id, database, collection));
        self.read_over(id, &name.database, cx);
    }

    /// The databases of the server and the collections of this one are read again. Those known
    /// show until then.
    pub fn read_over(&mut self, id: ConnectionId, database: &str, cx: &mut Context<Self>) {
        let Some(tree) = self.readers.get_mut(&id) else {
            return;
        };
        match tree.reader.clone() {
            Some(reader) => {
                let collections = Want::DocumentCollections(database.into());
                for want in [Want::Databases, collections] {
                    let reading = read(id, want.clone(), reader.clone(), cx);
                    // One on its way may have asked before the change.
                    tree.reading.insert(want, reading);
                }
            }
            None => {
                tree.databases.names = Load::default();
                tree.databases.forget(database);
            }
        }
        self.rebuild(cx);
    }

    /// The row of a new collection comes into view with the read that has it, below the one before
    /// it.
    fn show_new(&mut self) {
        let row = self.shows.as_ref().and_then(|key| self.position(key));
        let Some(ix) = row else {
            return;
        };
        self.shows = None;
        // The list has not laid the new row out: where it comes is known from the one before it.
        let before = ix.saturating_sub(1);
        let seen = self.list.viewport_bounds();
        let in_view = self.list.bounds_for_item(before).is_some_and(|before| {
            before.top() >= seen.top() && before.bottom() + before.size.height <= seen.bottom()
        });
        if !in_view {
            self.list.scroll_to(ListOffset {
                item_ix: before,
                offset_in_item: px(0.),
            });
        }
    }

    /// The database picked went with its last collection.
    pub(super) fn pick_what_is_left(&mut self) {
        let Some(key @ NodeKey::Database(id, _)) = self.picked.only() else {
            return;
        };
        let id = *id;
        let read = self.readers.get(&id);
        let is_read = read.is_some_and(|tree| tree.databases.names.loaded().is_some());
        let connection = NodeKey::Connection(id);
        if is_read && self.position(key).is_none() && self.open.contains(&connection) {
            self.picked.set(Some(connection));
        }
    }

    /// The collections that the app is writing to.
    pub fn set_writing(
        &mut self,
        writing: HashSet<(ConnectionId, CollectionName)>,
        cx: &mut Context<Self>,
    ) {
        if self.writing != writing {
            self.writing = writing;
            cx.notify();
        }
    }

    /// The same for the indexes of a collection.
    pub fn indexes_read(
        &mut self,
        id: ConnectionId,
        name: &CollectionName,
        indexes: Vec<DocumentIndex>,
        cx: &mut Context<Self>,
    ) {
        let tree = self.readers.get_mut(&id);
        let known = tree.and_then(|tree| tree.databases.indexes.get_mut(name));
        if let Some(known) = known.filter(|known| known.loaded().is_some()) {
            *known = Load::Loaded(Arc::new(indexes));
            self.rebuild(cx);
        }
    }

    /// The tree read the collections of the database, and this one is not there.
    pub fn lacks_collection(&self, id: ConnectionId, name: &CollectionName) -> bool {
        let tree = self.readers.get(&id);
        let known = tree.and_then(|tree| tree.databases.collections.get(&name.database));
        known.and_then(Load::loaded).is_some_and(|known| {
            let mut known = known.iter();
            // Those the server keeps for itself are not in its list.
            !name.collection.starts_with("system.")
                && !known.any(|collection| collection.name == name.collection)
        })
    }

    /// The tab of the collection of documents `key` is.
    pub(super) fn open_documents(
        &mut self,
        key: &NodeKey,
        page: DocumentsPage,
        cx: &mut Context<Self>,
    ) {
        if let Some((saved, name)) = self.documents_of(key) {
            cx.emit(SidebarEvent::OpenDocuments(saved, name, page));
        }
    }

    pub(super) fn export_collection(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        if let Some((saved, name)) = self.documents_of(key) {
            cx.emit(SidebarEvent::ExportCollection(saved, name));
        }
    }

    /// Create Index… of the indexes that `key` is, or Drop Index… of the one that it is.
    pub(super) fn change_indexes(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        let Some((connection, name, collection)) = self.collection_of(key) else {
            return;
        };
        let collection = collection.clone();
        let drops = match key {
            NodeKey::DocumentIndex(_, _, _, index) => {
                let tree = self.readers.get(&connection);
                let known = tree.and_then(|tree| tree.databases.indexes.get(&name)?.loaded());
                let mut known = known.into_iter().flat_map(|known| known.iter());
                let Some(index) = known.find(|known| known.name == **index) else {
                    return;
                };
                Some(index.clone())
            }
            _ => None,
        };
        cx.emit(SidebarEvent::ChangeIndexes {
            connection,
            name,
            collection,
            drops,
        });
    }

    /// New Collection… of the database `key` is.
    pub(super) fn new_collection(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        if let (Some(saved), Some(database)) = (self.saved_of(key), key.database()) {
            let (saved, database) = (saved.clone(), database.to_string());
            cx.emit(SidebarEvent::NewCollection(saved, database));
        }
    }

    /// Drop Collection… or Drop View… of the row `key`.
    pub(super) fn drop_collection(&mut self, key: &NodeKey, cx: &mut Context<Self>) {
        let Some((_, name, collection)) = self.collection_of(key) else {
            return;
        };
        let collection = collection.clone();
        if let Some(saved) = self.saved_of(key).cloned() {
            cx.emit(SidebarEvent::DropCollection(saved, name, collection));
        }
    }

    pub(super) fn is_document_view(&self, key: &NodeKey) -> bool {
        let of_it = self.collection_of(key);
        of_it.is_some_and(|(_, _, it)| matches!(it.kind, CollectionKind::View { .. }))
    }

    /// Why no collection can be made in the database that `key` is, whatever the connection.
    pub(super) fn new_collection_off(&self, key: &NodeKey, cx: &App) -> Option<Cow<'static, str>> {
        // The driver tells the databases there can be none in, whatever the name.
        let name = CollectionName::new(&**key.database()?, "a");
        self.texts_of(key, cx)?
            .collection_command(&name)
            .err()
            .map(Cow::from)
    }

    /// The same for dropping the collection that `key` is.
    pub(super) fn drop_collection_off(&self, key: &NodeKey, cx: &App) -> Option<Cow<'static, str>> {
        let Some((id, name, collection)) = self.collection_of(key) else {
            return Some(t!("documents.not_listed"));
        };
        if let Err(why) = self.texts_of(key, cx)?.collection_drop(&name) {
            return Some(why.into());
        }
        if collection.kind == CollectionKind::TimeSeries {
            return Some(t!("collections.time_series", name = name.collection));
        }
        let writing = self.writing.contains(&(id, name.clone()));
        writing.then(|| t!("collections.writing", name = name.collection))
    }

    fn texts_of(&self, key: &NodeKey, cx: &App) -> Option<DocumentTexts> {
        let kind = self.saved_of(key)?.config.kind;
        cx.global::<EngineBridge>().engine().document_texts(kind)
    }

    /// Why nothing can be done to the indexes that `key` is, whatever the connection.
    pub(super) fn indexes_off(&self, key: &NodeKey) -> Option<Cow<'static, str>> {
        let (_, name, collection) = self.collection_of(key)?;
        if collection.kind == CollectionKind::TimeSeries {
            return Some(t!("indexes.time_series", name = name.collection));
        }
        match key {
            NodeKey::DocumentIndex(_, _, _, index) => {
                index_off(index).map(|why| why.to_string().into())
            }
            _ => None,
        }
    }

    /// The collection that the row `key` is under, as the tree read it.
    fn collection_of(
        &self,
        key: &NodeKey,
    ) -> Option<(ConnectionId, CollectionName, &DocumentCollection)> {
        let (id, (database, name)) = (key.connection()?, key.documents()?);
        let collections = &self.readers.get(&id)?.databases.collections;
        let mut collections = collections.get(&**database)?.loaded()?.iter();
        let collection = collections.find(|collection| collection.name == **name)?;
        Some((id, CollectionName::new(&**database, &**name), collection))
    }

    fn documents_of(&self, key: &NodeKey) -> Option<(SavedConnection, CollectionName)> {
        let NodeKey::Documents(_, database, name) = key else {
            return None;
        };
        let saved = self.saved_of(key)?.clone();
        Some((saved, CollectionName::new(database.as_ref(), name.as_ref())))
    }

    /// Double-click and `Enter` on a collection, and Open Collection and Open Properties of its
    /// menu.
    pub(super) fn open_collection(
        &mut self,
        key: &NodeKey,
        page: CollectionPage,
        cx: &mut Context<Self>,
    ) {
        if let (Some(name), Some(saved)) = (key.collection(), self.saved_of(key)) {
            cx.emit(SidebarEvent::OpenCollection(
                saved.clone(),
                name.to_string(),
                page,
            ));
        }
    }
}

/// A part of the tree as the server answered it.
enum Part {
    Collections(Result<Vec<String>, Error>),
    Collection(Arc<str>, Result<CollectionInfo, Error>),
    Databases(Result<Vec<String>, Error>),
    DocumentCollections(Arc<str>, Result<Vec<DocumentCollection>, Error>),
    DocumentIndexes(CollectionName, Result<Vec<DocumentIndex>, Error>),
}

impl Part {
    /// Of a read that never came back.
    fn failed(want: &Want, error: Error) -> Option<Self> {
        Some(match want {
            Want::Collections => Self::Collections(Err(error)),
            Want::Collection(name) => Self::Collection(name.clone(), Err(error)),
            Want::Databases => Self::Databases(Err(error)),
            Want::DocumentCollections(name) => Self::DocumentCollections(name.clone(), Err(error)),
            Want::DocumentIndexes(database, name) => {
                Self::DocumentIndexes(CollectionName::new(&**database, &**name), Err(error))
            }
            _ => return None,
        })
    }

    fn lost(&self) -> bool {
        let error = match self {
            Self::Collections(read) | Self::Databases(read) => read.as_ref().err(),
            Self::Collection(_, read) => read.as_ref().err(),
            Self::DocumentCollections(_, read) => read.as_ref().err(),
            Self::DocumentIndexes(_, read) => read.as_ref().err(),
        };
        error.is_some_and(connect::is_lost)
    }
}

fn loaded<T>(answer: Result<T, Error>) -> Load<T> {
    match answer {
        Ok(value) => Load::Loaded(Arc::new(value)),
        Err(error) => Load::Failed(error),
    }
}

fn open(saved: SavedConnection, cx: &mut Context<Sidebar>) -> Task<()> {
    let id = saved.id;
    let opening = connect::open_reader(&saved, cx);
    cx.spawn(async move |this, cx| {
        let result = opening.await;
        let result = result
            .map(|(reader, _)| reader)
            .map_err(|failure| failure.reason);
        let _ = this.update(cx, |this, cx| this.reader_connected(id, result, cx));
    })
}

async fn read_points(want: Want, points: PointsHandle) -> Option<Part> {
    Some(match want {
        Want::Collections => Part::Collections(points.collections().await),
        Want::Collection(name) => {
            let info = points.collection(&name).await;
            Part::Collection(name, info)
        }
        _ => return None,
    })
}

async fn read_documents(want: Want, documents: DocumentsHandle) -> Option<Part> {
    Some(match want {
        Want::Databases => Part::Databases(documents.databases().await),
        Want::DocumentCollections(database) => {
            let collections = documents.collections(&database).await;
            Part::DocumentCollections(database, collections)
        }
        Want::DocumentIndexes(database, name) => {
            let name = CollectionName::new(&*database, &*name);
            let indexes = documents.indexes(&name).await;
            Part::DocumentIndexes(name, indexes)
        }
        _ => return None,
    })
}

fn read(id: ConnectionId, want: Want, reader: Reader, cx: &mut Context<Sidebar>) -> Task<()> {
    let asked = want.clone();
    let reading = cx.global::<EngineBridge>().spawn(async move {
        match reader {
            Reader::Points(points) => read_points(asked, points).await,
            Reader::Documents(documents) => read_documents(asked, documents).await,
        }
    });
    cx.spawn(async move |this, cx| {
        let part = reading.await.unwrap_or_else(|_| {
            let stopped = Error::ConnectionLost {
                message: t!("connection.engine_stopped").into_owned(),
            };
            Part::failed(&want, stopped)
        });
        if let Some(part) = part {
            let _ = this.update(cx, |this, cx| this.part_read(id, want, part, cx));
        }
    })
}
