//! One metadata connection and cache per saved connection, shared by the schema tree and the DDL
//! tabs.

use std::collections::HashMap;

use gpui_kit::{App, Global};
use qd_engine::Metadata;
use qd_store::{ConnectionId, SavedConnection};

use crate::bridge::EngineBridge;

#[derive(Default)]
pub struct Catalogs(HashMap<ConnectionId, Metadata>);

impl Global for Catalogs {}

impl Catalogs {
    /// The metadata of `saved`, made on first use without connecting.
    pub fn of(saved: &SavedConnection, cx: &mut App) -> Metadata {
        if let Some(metadata) = Self::get(saved.id, cx) {
            return metadata;
        }
        let metadata = cx.global::<EngineBridge>().engine().metadata(&saved.config);
        cx.default_global::<Self>()
            .0
            .insert(saved.id, metadata.clone());
        metadata
    }

    pub fn get(id: ConnectionId, cx: &App) -> Option<Metadata> {
        cx.try_global::<Self>()?.0.get(&id).cloned()
    }

    pub fn all(cx: &App) -> Vec<(ConnectionId, Metadata)> {
        cx.try_global::<Self>().map_or_else(Vec::new, |catalogs| {
            catalogs
                .0
                .iter()
                .map(|(id, metadata)| (*id, metadata.clone()))
                .collect()
        })
    }

    /// The saved connection was edited, deleted or disconnected: its metadata connection closes
    /// and its cache goes with it.
    pub fn forget(id: ConnectionId, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let Some(metadata) = cx.global_mut::<Self>().0.remove(&id) else {
            return;
        };
        drop(
            cx.global::<EngineBridge>()
                .spawn(async move { metadata.close().await }),
        );
    }

    /// On quit, for the window to close them with the sessions.
    pub fn take_all(cx: &mut App) -> Vec<Metadata> {
        if !cx.has_global::<Self>() {
            return Vec::new();
        }
        cx.global_mut::<Self>()
            .0
            .drain()
            .map(|(_, metadata)| metadata)
            .collect()
    }
}
