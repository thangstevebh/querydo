//! The connection the tree reads the collections of a database without SQL over: one for the tree,
//! apart from those of the tabs. It opens the first time a node needs it; each part is read when
//! its node opens.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::*;
use qd_core::Error;
use qd_engine::{Load, PointsHandle};
use qd_store::{CollectionPage, ConnectionId, SavedConnection};
use rust_i18n::t;

use super::{Sidebar, SidebarEvent};
use crate::bridge::EngineBridge;
use crate::connect;
use crate::tree::{Collections, NodeKey, Phase, Want};

pub(super) struct PointTree {
    pub phase: Phase,
    pub read: Collections,
    points: Option<PointsHandle>,
    connecting: Option<Task<()>>,
    reading: HashMap<Want, Task<()>>,
}

impl Default for PointTree {
    fn default() -> Self {
        Self {
            phase: Phase::Closed,
            read: Collections::default(),
            points: None,
            connecting: None,
            reading: HashMap::new(),
        }
    }
}

impl PointTree {
    pub fn is_connected(&self) -> bool {
        self.points.is_some()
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
    pub(super) fn want_points(&mut self, id: ConnectionId, want: Want, cx: &mut Context<Self>) {
        let Some(saved) = self.connection(id).cloned() else {
            return;
        };
        let tree = self.points.entry(id).or_default();
        match (&tree.phase, &tree.points) {
            (Phase::Connecting | Phase::Failed(_), _) => {}
            (Phase::Open | Phase::Closed, Some(points)) => {
                tree.reading
                    .entry(want.clone())
                    .or_insert_with(|| read(id, want, points.clone(), cx));
            }
            (Phase::Open | Phase::Closed, None) => {
                tree.phase = Phase::Connecting;
                tree.connecting = Some(open(saved, cx));
            }
        }
    }

    fn points_connected(
        &mut self,
        id: ConnectionId,
        result: Result<PointsHandle, SharedString>,
        cx: &mut Context<Self>,
    ) {
        let Some(tree) = self.points.get_mut(&id) else {
            return;
        };
        tree.connecting = None;
        match result {
            Ok(points) => {
                tree.phase = Phase::Open;
                tree.points = Some(points);
            }
            Err(reason) => {
                let text = t!("connection.not_connected", reason = reason);
                tree.phase = Phase::Failed(text.as_ref().into());
            }
        }
        self.rebuild(cx);
    }

    fn points_read(&mut self, id: ConnectionId, answer: Answer, cx: &mut Context<Self>) {
        let Some(tree) = self.points.get_mut(&id) else {
            return;
        };
        if answer.lost() {
            // The next read opens a new one: the driver opens its own again, but not SSH.
            tree.phase = Phase::Closed;
            tree.reading.clear();
            connect::close_points(tree.points.take(), cx);
        }
        match answer {
            Answer::Names(names) => {
                tree.reading.remove(&Want::Collections);
                tree.read.names = loaded(names);
            }
            Answer::Info(name, info) => {
                tree.reading.remove(&Want::Collection(name.clone()));
                tree.read.infos.insert(name.to_string(), loaded(info));
            }
        }
        self.rebuild(cx);
    }

    /// Refresh and Retry: what was read goes, and is read again as far as it shows. A
    /// connection that failed to open tries again.
    pub(super) fn refresh_points(
        &mut self,
        id: ConnectionId,
        key: &NodeKey,
        cx: &mut Context<Self>,
    ) {
        if let Some(tree) = self.points.get_mut(&id) {
            match key.collection() {
                Some(name) => {
                    tree.reading.remove(&Want::Collection(name.clone()));
                    tree.read.infos.remove(&**name);
                }
                None => {
                    tree.reading.clear();
                    tree.read = Collections::default();
                }
            }
            if matches!(tree.phase, Phase::Failed(_)) {
                tree.phase = Phase::Closed;
            }
        }
        self.rebuild(cx);
    }

    /// The branch opens again after its connection failed: it is tried again.
    pub(super) fn retry_points(&mut self, id: ConnectionId) {
        if let Some(tree) = self.points.get_mut(&id)
            && matches!(tree.phase, Phase::Failed(_))
        {
            tree.phase = Phase::Closed;
        }
    }

    /// Those of the connections `gone` names close.
    pub(super) fn drop_points(&mut self, gone: impl Fn(ConnectionId) -> bool, cx: &App) {
        let gone = self.points.extract_if(|id, _| gone(*id));
        connect::close_points(gone.filter_map(|(_, tree)| tree.points), cx);
    }

    /// On quit, for the window to close them with the sessions.
    pub fn take_points(&mut self) -> Vec<PointsHandle> {
        self.points
            .drain()
            .filter_map(|(_, tree)| tree.points)
            .collect()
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

enum Answer {
    Names(Result<Vec<String>, Error>),
    Info(Arc<str>, Result<qd_core::CollectionInfo, Error>),
}

impl Answer {
    fn lost(&self) -> bool {
        match self {
            Self::Names(answer) => answer.as_ref().is_err_and(connect::is_lost),
            Self::Info(_, answer) => answer.as_ref().is_err_and(connect::is_lost),
        }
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
    let opening = connect::open_points(&saved, cx);
    cx.spawn(async move |this, cx| {
        let result = opening.await;
        let result = result
            .map(|(points, _)| points)
            .map_err(|failure| failure.reason);
        let _ = this.update(cx, |this, cx| this.points_connected(id, result, cx));
    })
}

fn read(id: ConnectionId, want: Want, points: PointsHandle, cx: &mut Context<Sidebar>) -> Task<()> {
    let name = match want {
        Want::Collection(name) => Some(name),
        _ => None,
    };
    let asked = name.clone();
    let reading = cx.global::<EngineBridge>().spawn(async move {
        match asked {
            Some(name) => {
                let info = points.collection(&name).await;
                Answer::Info(name, info)
            }
            None => Answer::Names(points.collections().await),
        }
    });
    cx.spawn(async move |this, cx| {
        let answer = reading.await.unwrap_or_else(|_| {
            let stopped = Error::ConnectionLost {
                message: t!("connection.engine_stopped").into_owned(),
            };
            match name {
                Some(name) => Answer::Info(name, Err(stopped)),
                None => Answer::Names(Err(stopped)),
            }
        });
        let _ = this.update(cx, |this, cx| this.points_read(id, answer, cx));
    })
}
