//! Keys that hold the ids of documents of another collection. The server keeps no relations, so the
//! user says once where a key points, and the connection remembers it. A cell of such a key opens
//! the tab of that collection with the FILTER that finds its documents.

use gpui_kit::*;
use qd_core::{CollectionName, DocumentCollection, DocumentColumn, IdFilter, MOST_IDS, NoIds};
use qd_engine::DocumentsHandle;
use qd_store::{DocumentsPage, LinkedKey, SavedConnection};
use rust_i18n::t;

use super::{Changed, DocumentsView, PARTS, Sent};
use crate::bridge::EngineBridge;
use crate::connect;
use crate::grid::LinkedCol;
use crate::reading::{Area, failure_text};
use crate::result::count;
use crate::result_view::small_button;
use crate::ui;
use crate::window::MainWindow;

/// Where a key of this collection points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub path: Vec<String>,
    pub to: CollectionName,
    /// The server no longer has the collection.
    pub gone: bool,
}

/// What a cell leads to.
#[derive(Clone, Debug, PartialEq)]
pub struct Lead {
    pub key: LinkedKey,
    pub ids: IdFilter,
    /// Not known until the user says it.
    pub to: Option<Link>,
}

/// Where `←` and `⌘[` go back to: the tab an id was followed from. The workspace does not keep it.
#[derive(Clone)]
pub struct Back {
    pub tab: WeakEntity<DocumentsView>,
    pub title: SharedString,
}

/// The ids the tab was opened for.
pub(super) struct Followed {
    key: LinkedKey,
    ids: IdFilter,
    /// The FILTER as it took them, on one line.
    line: String,
}

#[derive(Default)]
pub(super) struct Links {
    known: Vec<Link>,
    followed: Option<Followed>,
    back: Option<Back>,
}

/// What the dialog that asks where a key points lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Names {
    Databases,
    /// Of this database.
    Collections(String),
}

pub enum Listed {
    Databases(Vec<String>),
    Collections(Vec<DocumentCollection>),
}

/// `customers`, or `crm.customers` when it is in another database than `from`.
pub fn name_from(from: &CollectionName, to: &CollectionName) -> String {
    match from.database == to.database {
        true => to.collection.clone(),
        false => to.to_string(),
    }
}

/// Why the value of `key` leads to no document.
pub fn no_ids(why: NoIds, key: &str) -> SharedString {
    match why {
        NoIds::Missing => t!("documents.missing", key = key),
        NoIds::Null => t!("link.is_null"),
        NoIds::Empty => t!("link.no_ids"),
        NoIds::TooMany(ids) => t!("link.too_many", ids = count(ids), most = count(MOST_IDS)),
        NoIds::NotAnId => t!("link.not_an_id"),
    }
    .into()
}

impl DocumentsView {
    pub fn links(&self) -> &[Link] {
        &self.links.known
    }

    /// The links of the connection that are about this collection, as they are now.
    pub fn set_links(&mut self, links: Vec<Link>, cx: &mut Context<Self>) {
        if self.links.known == links {
            return;
        }
        self.links.known = links;
        for page in PARTS {
            let Some(shown) = &self.part(page).shown else {
                continue;
            };
            let columns = self.columns_of(page, cx);
            let linked = self.linked(page, &shown.sent, &columns);
            shown.table.clone().update(cx, |table, cx| {
                if let Some(served) = &mut table.delegate_mut().served {
                    served.links = linked;
                    cx.notify();
                }
            });
        }
        cx.notify();
    }

    /// The columns that point at another collection, in the documents of a read.
    pub(super) fn linked(
        &self,
        page: DocumentsPage,
        sent: &Sent,
        columns: &[DocumentColumn],
    ) -> Vec<LinkedCol> {
        if !kept(page, sent) {
            return Vec::new();
        }
        let from = self.name();
        let columns = columns.iter().enumerate();
        let linked = columns.filter_map(|(col, column)| {
            let link = self.link_at(column.path.as_ref()?)?;
            Some(LinkedCol {
                col,
                to: name_from(&from, &link.to).into(),
                gone: link.gone,
            })
        });
        linked.collect()
    }

    fn link_at(&self, path: &[String]) -> Option<&Link> {
        self.links.known.iter().find(|link| link.path == path)
    }

    /// The key of a column of the grid, when a link can be about it; else why not.
    pub fn linked_key(&self, col: usize, cx: &App) -> Result<LinkedKey, SharedString> {
        let page = self.record.page;
        let sent = self.part(page).shown.as_ref().map(|shown| &shown.sent);
        if self.deleted {
            return Err(t!("table.no_connection").into());
        }
        if !sent.is_some_and(|sent| kept(page, sent)) {
            return Err(t!("link.changed").into());
        }
        let column = self.columns(cx).into_iter().nth(col);
        let path = column.and_then(|column| column.path);
        Ok(LinkedKey {
            collection: self.name(),
            path: path.ok_or_else(|| SharedString::from(t!("link.no_column")))?,
        })
    }

    /// Where the cell at `row` (as loaded or added) and `col` of the grid leads, else why nowhere.
    pub fn lead(&self, row: usize, col: usize, cx: &App) -> Result<Lead, SharedString> {
        let key = self.linked_key(col, cx)?;
        let grid = self.shown_table().map(|table| table.read(cx).delegate());
        if grid.is_some_and(|grid| grid.edit.is_edited(row, col)) {
            return Err(t!("follow.edited").into());
        }
        if grid.is_some_and(|grid| grid.is_made_id_at(row, col)) {
            return Err(t!("follow.new_row").into());
        }
        let document = grid.and_then(|grid| grid.read_of(row));
        let ids = document.and_then(|(documents, row)| documents.id_filter(row, &key.path));
        let ids = ids.unwrap_or(Err(NoIds::Missing));
        Ok(Lead {
            ids: ids.map_err(|why| no_ids(why, &qd_core::path_name(&key.path)))?,
            to: self.link_at(&key.path).cloned(),
            key,
        })
    }

    /// What the tab knows of its collection: whether the server still has it.
    pub fn is_gone(&self) -> Option<bool> {
        if PARTS.iter().any(|page| self.part(*page).area == Area::Gone) {
            return Some(true);
        }
        let read = PARTS.iter().any(|page| self.part(*page).shown.is_some());
        read.then_some(false)
    }

    pub fn back(&self) -> Option<&Back> {
        let back = self.links.back.as_ref();
        back.filter(|back| back.tab.upgrade().is_some())
    }

    /// The ids of a cell followed to this collection: they take the place of the filter and the
    /// sort, and the documents are read. Without `back`, for a key that points at its own
    /// collection, the way back stays the one there was.
    pub fn follow_here(
        &mut self,
        key: LinkedKey,
        ids: IdFilter,
        back: Option<Back>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if back.is_some() {
            self.links.back = back;
        }
        self.set_page(DocumentsPage::Data, window, cx);
        self.record.order.clear();
        self.keep_sort();
        self.wake();
        self.replace_filter(ids.text.clone(), None, window, cx);
        self.read_again(cx);
        let line = self.one_line(self.filter.field.text(cx));
        self.links.followed = Some(Followed { key, ids, line });
        cx.emit(Changed);
    }

    /// The ids followed here, when the filter of `text` is still theirs.
    fn followed(&self, text: &str) -> Option<&Followed> {
        let followed = self.links.followed.as_ref()?;
        (self.one_line(text.to_owned()) == followed.line).then_some(followed)
    }

    /// What Change… of the page of an id not found asks again.
    pub fn followed_ids(&self) -> Option<(LinkedKey, IdFilter)> {
        let followed = self.links.followed.as_ref()?;
        Some((followed.key.clone(), followed.ids.clone()))
    }

    /// The connection of a part of the tab, for a dialog over it. The part in front has the one
    /// opened now when none has any.
    pub(super) fn connection_now(
        &mut self,
        saved: &SavedConnection,
        cx: &mut Context<Self>,
    ) -> Task<Result<DocumentsHandle, SharedString>> {
        let mut parts = PARTS.iter();
        if let Some(open) = parts.find_map(|page| self.part(*page).documents.clone()) {
            return Task::ready(Ok(open));
        }
        let page = self.record.page;
        let opening = connect::open_documents(saved, self.memory.clone(), cx);
        cx.spawn(async move |this, cx| {
            let opened = opening.await.map_err(|failure| {
                SharedString::from(t!("connection.not_connected", reason = failure.reason))
            });
            let (documents, _) = opened?;
            let kept = this.update(cx, |this, cx| {
                cx.notify();
                let part = this.part_mut(page);
                part.documents.get_or_insert(documents).clone()
            });
            kept.map_err(|_| t!("connection.engine_stopped").into())
        })
    }

    /// The databases or the collections of the server, for the question where a key points. It
    /// connects when no part of the tab does.
    pub fn list_names(
        &mut self,
        names: Names,
        saved: &SavedConnection,
        cx: &mut Context<Self>,
    ) -> Task<Result<Listed, SharedString>> {
        let connecting = self.connection_now(saved, cx);
        cx.spawn(async move |this, cx| {
            let stopped = || SharedString::from(t!("connection.engine_stopped"));
            let documents = connecting.await?;
            let asking = this.update(cx, |_, cx| {
                cx.global::<EngineBridge>().spawn(async move {
                    match names {
                        Names::Databases => documents.databases().await.map(Listed::Databases),
                        Names::Collections(database) => {
                            let listed = documents.collections(&database).await;
                            listed.map(Listed::Collections)
                        }
                    }
                })
            });
            let listed = asking.map_err(|_| stopped())?.await;
            listed.map_err(|_| stopped())?.map_err(|error| {
                let _ = this.update(cx, |this, cx| {
                    if connect::is_lost(&error) {
                        for page in PARTS {
                            connect::close_readers(this.part_mut(page).documents.take(), cx);
                        }
                        cx.notify();
                    }
                });
                failure_text(&error)
            })
        })
    }
}

/// The documents of a read are those of the collection, as the server has them.
fn kept(page: DocumentsPage, sent: &Sent) -> bool {
    page == DocumentsPage::Data || sent.ran.as_ref().is_some_and(|ran| ran.keeps)
}

/// In place of the grid when the collection has none of the ids followed there, or is gone: the
/// link may be wrong.
pub(super) fn not_there(
    view: &DocumentsView,
    name: Option<&str>,
    cx: &Context<MainWindow>,
) -> Option<AnyElement> {
    let gone = view.data.area == Area::Gone && view.data.shown.is_none();
    let text = match (&view.data.shown, gone) {
        (Some(shown), _) => shown.sent.text.clone(),
        (None, true) => view.filter.field.text(cx),
        (None, false) => return None,
    };
    let followed = view.followed(&text)?;
    let collection = &view.record.collection;
    let text = match gone {
        true => crate::reading::gone_text(collection, name?),
        false if followed.ids.many => t!("link.none_there", collection = collection).into_owned(),
        false => t!("link.not_there", collection = collection).into_owned(),
    };
    let key = qd_core::path_name(&followed.key.path);
    let hint = t!("link.may_differ", key = key).into();
    let change = small_button("link-change", None, t!("link.change").into(), cx)
        .on_click(cx.listener(|this, _, window, cx| this.change_followed(window, cx)));
    let back = view.back().map(|back| {
        let icon = Some(gpui_kit::assets::IconName::ArrowLeft);
        small_button("link-back", icon, back.title.clone(), cx)
            .on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx)))
    });
    let page = ui::empty::empty("documents-not-there", text, Some(hint), cx).child(
        gpui_kit::component::h_flex()
            .gap(px(8.))
            .child(change)
            .children(back),
    );
    Some(page.into_any_element())
}
