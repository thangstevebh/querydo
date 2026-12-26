//! The tabs kept between launches: `workspace.json` and `tabs/*.sql` of `qd-store`, read when the
//! window opens, written on the background executor. The queries the app keeps open with them.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};

use gpui_kit::{App, Global, Task};
use qd_store::{
    CollectionTab, DocumentsTab, QueryId, QueryStore, StoreError, Tab, TabKind, VisualStore,
    Workspace, WorkspaceIndex,
};
use rust_i18n::t;

use crate::sql_file::{self, ReadError};
use crate::visual::files::{Trouble, trouble_of};

/// querydesk still held its folder when the app started, so the app works in that folder and the
/// workspace is querydesk's.
pub static OLD_APP_OPEN: AtomicBool = AtomicBool::new(false);

/// The note above the tabs while another app holds the workspace.
pub fn in_use_notice(old_app: bool) -> Cow<'static, str> {
    if old_app {
        t!("notice.old_app")
    } else {
        t!("notice.in_use")
    }
}

pub struct Workspaces {
    /// `None` when another querydo holds the folder, or it cannot be read: tabs then live
    /// only while this app runs.
    pub workspace: Option<Arc<Workspace>>,
    pub index: WorkspaceIndex,
    /// Another querydo holds the workspace.
    pub in_use: bool,
    /// `None` when another querydo holds it or `queries.json` cannot be read: new tabs are then
    /// drafts, as before the app kept queries.
    pub queries: Option<Arc<QueryStore>>,
    /// Why there is no store, for the Queries branch of the tree.
    pub queries_problem: Option<String>,
    /// The last write to the store that failed, until one works again.
    pub query_failure: Option<String>,
    /// Counts the writes to the store: the tree lists the queries again after each.
    pub query_changes: u64,
    /// The canvases of the Visual tab; `None` as the queries.
    pub visual: Option<Arc<VisualStore>>,
    pub visual_trouble: Option<Trouble>,
}

impl Global for Workspaces {}

impl Workspaces {
    /// `dir` `None` is `<data dir>/workspace` (`QD_DATA_DIR`). The queries are in `queries` beside
    /// it, the canvases in `visual`; drafts of the workspace move there the first time.
    pub fn open(dir: Option<PathBuf>) -> Self {
        let beside = |name: &str| {
            dir.as_ref()
                .map(|dir| dir.parent().unwrap_or(dir).join(name))
        };
        let (queries_dir, visual_dir) = (beside("queries"), beside("visual"));
        let opened = match dir {
            Some(dir) => Workspace::open(dir),
            None => Workspace::open_default(),
        };
        let mut this = match opened {
            Ok((workspace, index)) => Self {
                workspace: Some(Arc::new(workspace)),
                index,
                ..Self::none()
            },
            Err(error) => {
                let in_use = matches!(error, StoreError::WorkspaceInUse { .. });
                if in_use {
                    tracing::warn!("another querydo holds the workspace: {error}");
                } else {
                    tracing::error!("cannot open the workspace: {error}");
                }
                Self {
                    in_use,
                    ..Self::none()
                }
            }
        };
        let queries = match queries_dir {
            Some(dir) => QueryStore::open(dir),
            None => QueryStore::open_default(),
        };
        match queries {
            Ok(store) => this.queries = Some(Arc::new(store)),
            Err(error) => {
                this.queries_problem = Some(match &error {
                    StoreError::WorkspaceInUse { .. } => {
                        tracing::warn!("another querydo holds the queries: {error}");
                        t!("tree.queries_in_use").into_owned()
                    }
                    _ => {
                        tracing::error!("cannot open the queries: {error}");
                        t!("tree.queries_unreadable", reason = error).into_owned()
                    }
                });
            }
        }
        let visual = match visual_dir {
            Some(dir) => VisualStore::open(dir),
            None => VisualStore::open_default(),
        };
        match visual {
            Ok(store) => this.visual = Some(Arc::new(store)),
            Err(error) => {
                tracing::warn!("the canvases are not kept: {error}");
                this.visual_trouble = Some(trouble_of(&error));
            }
        }
        this.move_drafts();
        this
    }

    /// No workspace at all: for a window that keeps nothing.
    pub fn none() -> Self {
        Self {
            workspace: None,
            index: WorkspaceIndex::default(),
            in_use: false,
            queries: None,
            queries_problem: None,
            query_failure: None,
            query_changes: 0,
            visual: None,
            visual_trouble: None,
        }
    }

    /// Drafts become queries; a query with no text that no tab shows is left from a tab the app did
    /// not get to close, and goes.
    fn move_drafts(&mut self) {
        let (Some(workspace), Some(queries)) = (&self.workspace, &self.queries) else {
            return;
        };
        match queries.move_drafts(workspace, &mut self.index) {
            Ok(0) => {}
            Ok(moved) => tracing::info!("{moved} drafts moved to the saved queries"),
            Err(error) => tracing::error!("cannot move the drafts to the saved queries: {error}"),
        }
        let shown: HashSet<QueryId> = self.index.tabs.iter().filter_map(query_of).collect();
        for query in queries.list() {
            if query.blank
                && !shown.contains(&query.id)
                && let Err(error) = queries.delete(query.id)
            {
                tracing::warn!("cannot delete the empty query {}: {error}", query.id);
            }
        }
    }
}

pub fn query_of(tab: &Tab) -> Option<QueryId> {
    match tab.kind {
        TabKind::Query { query } => Some(query),
        _ => None,
    }
}

pub fn queries_of(cx: &App) -> Option<Arc<QueryStore>> {
    cx.try_global::<Workspaces>()?.queries.clone()
}

/// A tab of `workspace.json` with its text.
pub struct Restored {
    pub record: Tab,
    pub text: String,
    /// Of a file tab: the file starts with a byte order mark.
    pub bom: bool,
    /// Of a query tab: the name of its query.
    pub name: Option<String>,
}

/// A tab of the last launch, in the order [`in_place`] gives.
pub enum Kept {
    Query(Restored),
    Collection(CollectionTab),
    Documents(DocumentsTab),
}

/// `restored` with the collections of the index between them, where they were. The tabs left out
/// count too: a place is one among the tabs of the index.
pub fn in_place(restored: Vec<Restored>, index: &WorkspaceIndex) -> Vec<Kept> {
    let points = index.collections.iter();
    let points = points.map(|tab| (tab.place, Kept::Collection(tab.clone())));
    let documents = index.documents.iter();
    let documents = documents.map(|tab| (tab.place, Kept::Documents(tab.clone())));
    let mut collections: Vec<(usize, Kept)> = points.chain(documents).collect();
    collections.sort_by_key(|(place, _)| *place);
    let mut collections = collections.into_iter().peekable();
    let mut restored = restored.into_iter().peekable();
    let mut kept = Vec::new();
    let mut place = 0;
    for tab in &index.tabs {
        while let Some((_, tab)) = collections.next_if(|(at, _)| *at <= place) {
            kept.push(tab);
            place += 1;
        }
        if let Some(tab) = restored.next_if(|open| open.record.id == tab.id) {
            kept.push(Kept::Query(tab));
        }
        place += 1;
    }
    kept.extend(collections.map(|(_, tab)| tab));
    kept
}

/// The tabs of the index that can still open. A file tab whose file is gone or no longer UTF-8,
/// with no unsaved text kept, is left out: there is nothing to show. So is a query tab whose query
/// is gone or cannot be read; a query tab takes the connection of its query.
pub fn restore(
    workspace: &Workspace,
    index: &WorkspaceIndex,
    queries: Option<&QueryStore>,
) -> Vec<Restored> {
    let mut restored = Vec::new();
    for tab in &index.tabs {
        let mut record = tab.clone();
        if let TabKind::Query { query } = tab.kind {
            let Some(store) = queries else {
                tracing::warn!("tab {} left out: the saved queries cannot be read", tab.id);
                continue;
            };
            let Some(saved) = store.get(query) else {
                tracing::warn!("tab {} left out: its query {query} is gone", tab.id);
                continue;
            };
            match store.read_text(query) {
                Ok(text) => {
                    record.connection = saved.connection;
                    restored.push(Restored {
                        record,
                        text,
                        bom: false,
                        name: Some(saved.name),
                    });
                }
                Err(error) => tracing::warn!("tab {} left out: {error}", tab.id),
            }
            continue;
        }
        let kept = match workspace.read_tab(tab.id) {
            Ok(kept) => kept,
            Err(error) => {
                tracing::warn!("cannot read the text of tab {}: {error}", tab.id);
                None
            }
        };
        let (text, bom) = match &mut record.kind {
            TabKind::Draft { .. } => (kept.unwrap_or_default(), false),
            // It has no text: Data runs its `select` once loaded.
            TabKind::Table { .. } => (String::new(), false),
            TabKind::Query { .. } => unreachable!("read above"),
            TabKind::File {
                path,
                unsaved,
                seen,
            } => {
                let file = sql_file::read(path);
                match (kept.filter(|_| *unsaved), file) {
                    (Some(text), file) => (text, file.is_ok_and(|file| file.bom)),
                    (None, Ok(file)) => {
                        *unsaved = false;
                        *seen = Some(file.stamp);
                        (file.text, file.bom)
                    }
                    (None, Err(error)) => {
                        let why = match error {
                            ReadError::NotUtf8 => "is not UTF-8".to_owned(),
                            ReadError::Io(error) => error.to_string(),
                        };
                        tracing::warn!("tab {} left out: its file {why}", tab.id);
                        continue;
                    }
                }
            }
        };
        restored.push(Restored {
            record,
            text,
            bom,
            name: None,
        });
    }
    restored
}

/// Changes the saved queries after the change before it, off the main thread. Then the tree lists
/// them again, a failure shows in the status bar until a write works, and `then` learns whether it
/// worked.
pub fn change_queries(
    previous: Option<Task<()>>,
    what: &'static str,
    job: impl FnOnce(&QueryStore) -> Result<(), StoreError> + Send + 'static,
    then: impl FnOnce(bool, &mut App) + 'static,
    cx: &mut App,
) -> Task<()> {
    let Some(store) = queries_of(cx) else {
        return Task::ready(());
    };
    let written = cx.background_executor().spawn(async move {
        if let Some(previous) = previous {
            previous.await;
        }
        job(&store).map_err(|error| {
            tracing::error!("cannot write {what}: {error}");
            error.to_string()
        })
    });
    cx.spawn(async move |cx| {
        let written = written.await;
        cx.update(|cx| {
            let ok = written.is_ok();
            if let Some(workspaces) = cx.try_global::<Workspaces>() {
                let failure = written.err();
                if failure.is_some() || workspaces.query_failure.is_some() {
                    cx.global_mut::<Workspaces>().query_failure = failure;
                }
                cx.global_mut::<Workspaces>().query_changes += 1;
            }
            then(ok, cx);
        });
    })
}

/// Orders the writes of one file. Writes go one after the other, but when a window or a tab goes
/// away the last one is made on the spot, and one still queued may run after it: once a write
/// has landed, one stamped before it does nothing.
#[derive(Default)]
pub struct Newest {
    stamped: u64,
    landed: Arc<Mutex<u64>>,
}

impl Newest {
    pub fn stamp(&mut self) -> Stamp {
        self.stamped += 1;
        Stamp {
            stamp: self.stamped,
            landed: self.landed.clone(),
        }
    }
}

pub struct Stamp {
    stamp: u64,
    landed: Arc<Mutex<u64>>,
}

impl Stamp {
    /// Runs `job`, unless a write stamped after this one has landed.
    pub fn write(self, job: impl FnOnce() -> Result<(), StoreError>) -> Result<(), StoreError> {
        let mut landed = self.landed.lock().unwrap_or_else(PoisonError::into_inner);
        if *landed > self.stamp {
            return Ok(());
        }
        job()?;
        *landed = self.stamp;
        Ok(())
    }
}

/// Writes after the write before it, so the last one wins.
pub fn write(
    previous: Option<Task<()>>,
    what: &'static str,
    job: impl FnOnce() -> Result<(), StoreError> + Send + 'static,
    cx: &App,
) -> Task<()> {
    cx.background_executor().spawn(async move {
        if let Some(previous) = previous {
            previous.await;
        }
        if let Err(error) = job() {
            tracing::error!("cannot write {what}: {error}");
        }
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use qd_core::{CollectionName, RelationKind};
    use qd_store::{PropertiesPart, QueryId, TabId, TablePage};

    use super::*;

    #[test]
    fn the_note_names_querydesk_while_it_holds_the_folder() {
        assert_eq!(
            in_use_notice(false),
            "querydo is already open in another window. Tabs in this window are not kept when \
             you quit."
        );
        assert_eq!(
            in_use_notice(true),
            "querydesk is still open. Quit querydesk first, then open querydo again. Tabs in \
             this window are not kept when you quit."
        );
    }

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qd-desktop-workspace-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn file_tab(path: PathBuf, unsaved: bool) -> Tab {
        Tab::new(
            TabId::new(),
            TabKind::File {
                path,
                unsaved,
                seen: None,
            },
        )
    }

    #[test]
    fn tabs_come_back_with_their_text() {
        let root = dir("restore");
        let (workspace, _) = Workspace::open(root.join("workspace")).unwrap();
        let draft = Tab::new(
            TabId::new(),
            TabKind::Draft {
                title: "Query 1".into(),
            },
        );
        workspace.save_tab(draft.id, "select 1;").unwrap();
        let saved_file = root.join("saved.sql");
        fs::write(&saved_file, "\u{feff}select 2;").unwrap();
        let saved = file_tab(saved_file.clone(), false);
        let edited = file_tab(saved_file, true);
        workspace.save_tab(edited.id, "select 3;").unwrap();
        let gone = file_tab(root.join("gone.sql"), false);
        let shift_jis = root.join("shift-jis.sql");
        fs::write(&shift_jis, b"select '\x82\xa0';").unwrap();
        let not_utf8 = file_tab(shift_jis, false);
        let table = Tab::new(
            TabId::new(),
            TabKind::Table {
                namespace: "public".into(),
                relation: "orders".into(),
                relation_kind: RelationKind::Table,
                page: TablePage::Data,
                part: PropertiesPart::Columns,
                filter: "total > 0".into(),
                order: String::new(),
            },
        );

        let query = Tab::new(
            TabId::new(),
            TabKind::Query {
                query: QueryId::new(),
            },
        );

        let mut index = WorkspaceIndex::default();
        index.tabs = vec![draft, saved, edited, gone, not_utf8, table, query];
        let restored = restore(&workspace, &index, None);
        let texts: Vec<_> = restored
            .iter()
            .map(|tab| (tab.text.as_str(), tab.bom))
            .collect();
        assert_eq!(
            texts,
            [
                ("select 1;", false),
                ("select 2;", true),
                ("select 3;", true),
                ("", false)
            ]
        );
        assert!(matches!(restored[3].record.kind, TabKind::Table { .. }));
        assert!(matches!(
            restored[1].record.kind,
            TabKind::File { seen: Some(_), .. }
        ));
    }

    #[test]
    fn a_second_app_keeps_nothing() {
        let root = dir("in-use").join("workspace");
        let first = Workspaces::open(Some(root.clone()));
        assert!(first.workspace.is_some() && !first.in_use);
        assert!(first.queries.is_some() && first.queries_problem.is_none());
        let second = Workspaces::open(Some(root));
        assert!(second.workspace.is_none() && second.in_use);
        assert!(second.queries.is_none());
        assert!(first.visual.is_some() && first.visual_trouble.is_none());
        assert!(second.visual.is_none());
        assert_eq!(second.visual_trouble, Some(Trouble::InUse));
        assert_eq!(
            second.queries_problem.as_deref(),
            Some(t!("tree.queries_in_use").as_ref())
        );
    }

    /// A query tab opens with the name, text and connection of its query; one whose query is gone
    /// stays out.
    #[test]
    fn query_tabs_come_back_from_the_store() {
        let root = dir("query-tabs");
        let (workspace, _) = Workspace::open(root.join("workspace")).unwrap();
        let store = QueryStore::open(root.join("queries")).unwrap();
        let connection = qd_store::ConnectionId::new();
        let saved = store
            .create(
                QueryId::new(),
                "Order 42 items",
                Some(connection),
                "select 42;",
            )
            .unwrap();
        let mut tab = Tab::new(TabId::new(), TabKind::Query { query: saved.id });
        tab.connection = None;
        let gone = Tab::new(
            TabId::new(),
            TabKind::Query {
                query: QueryId::new(),
            },
        );
        let mut index = WorkspaceIndex::default();
        index.tabs = vec![tab.clone(), gone];
        assert!(restore(&workspace, &index, None).is_empty());
        let restored = restore(&workspace, &index, Some(&store));
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].record.id, tab.id);
        assert_eq!(restored[0].text, "select 42;");
        assert_eq!(restored[0].name.as_deref(), Some("Order 42 items"));
        assert_eq!(restored[0].record.connection, Some(connection));
    }

    /// The first launch with saved queries moves the drafts; an empty query no tab shows goes.
    #[test]
    fn drafts_move_and_stray_empty_queries_go() {
        let root = dir("move");
        let (workspace, _) = Workspace::open(root.join("workspace")).unwrap();
        let draft = Tab::new(
            TabId::new(),
            TabKind::Draft {
                title: "Query 3".into(),
            },
        );
        workspace.save_tab(draft.id, "select 3;").unwrap();
        let mut index = WorkspaceIndex::default();
        index.tabs = vec![draft.clone()];
        workspace.save_index(&index).unwrap();
        drop(workspace);
        let store = QueryStore::open(root.join("queries")).unwrap();
        let stray = store.create(QueryId::new(), "Query 9", None, "").unwrap();
        let kept = store
            .create(QueryId::new(), "Query 8", None, " select 8")
            .unwrap();
        drop(store);

        let opened = Workspaces::open(Some(root.join("workspace")));
        let store = opened.queries.as_ref().unwrap();
        let names: Vec<String> = store.list().into_iter().map(|query| query.name).collect();
        assert!(names.contains(&"Query 3".to_owned()), "{names:?}");
        assert!(store.get(stray.id).is_none());
        assert!(store.get(kept.id).is_some());
        let TabKind::Query { query } = opened.index.tabs[0].kind else {
            panic!("the draft is a query tab now");
        };
        assert_eq!(store.read_text(query).unwrap(), "select 3;");
        assert!(
            !root
                .join("workspace/tabs")
                .join(format!("{}.sql", draft.id))
                .exists()
        );
    }

    /// A write queued before the one made on the spot does nothing when it runs after it; one
    /// that failed does not count as landed.
    #[test]
    fn a_write_stamped_earlier_does_not_land_after_a_later_one() {
        let mut newest = Newest::default();
        let (first, second, third) = (newest.stamp(), newest.stamp(), newest.stamp());
        let mut written = Vec::new();
        assert!(
            third
                .write(|| Err(StoreError::QueryNotFound(QueryId::new())))
                .is_err()
        );
        second
            .write(|| {
                written.push(2);
                Ok(())
            })
            .unwrap();
        first
            .write(|| {
                written.push(1);
                Ok(())
            })
            .unwrap();
        newest
            .stamp()
            .write(|| {
                written.push(4);
                Ok(())
            })
            .unwrap();
        assert_eq!(written, [2, 4]);
    }

    /// The tabs of an index in the order the window opens them: `collections` at their places
    /// among `tabs` drafts, of which those in `left_out` cannot open. One named `shop.orders` is
    /// of documents.
    fn placed(tabs: usize, left_out: &[usize], collections: &[(&str, usize)]) -> Vec<String> {
        let connection = qd_store::ConnectionId::new();
        let mut index = WorkspaceIndex::default();
        index.tabs = (0..tabs)
            .map(|ix| {
                let title = format!("q{ix}");
                Tab::new(TabId::new(), TabKind::Draft { title })
            })
            .collect();
        for (name, place) in collections {
            match name.split_once('.') {
                Some((database, name)) => {
                    let name = CollectionName::new(database, name);
                    let mut tab = DocumentsTab::new(TabId::new(), connection, name);
                    tab.place = *place;
                    index.documents.push(tab);
                }
                None => {
                    let mut tab = CollectionTab::new(TabId::new(), connection, (*name).into());
                    tab.place = *place;
                    index.collections.push(tab);
                }
            }
        }
        let restored = index
            .tabs
            .iter()
            .enumerate()
            .filter(|(ix, _)| !left_out.contains(ix))
            .map(|(_, tab)| Restored {
                record: tab.clone(),
                text: String::new(),
                bom: false,
                name: None,
            })
            .collect();
        in_place(restored, &index)
            .into_iter()
            .map(|kept| match kept {
                Kept::Query(tab) => match tab.record.kind {
                    TabKind::Draft { title } => title,
                    other => panic!("{other:?}"),
                },
                Kept::Collection(tab) => tab.collection,
                Kept::Documents(tab) => tab.name().to_string(),
            })
            .collect()
    }

    #[test]
    fn collections_come_back_between_the_tabs_where_they_were() {
        assert_eq!(placed(2, &[], &[]), ["q0", "q1"]);
        assert_eq!(placed(0, &[], &[("b", 1), ("a", 0)]), ["a", "b"]);
        assert_eq!(
            placed(3, &[], &[("last", 5), ("first", 0), ("mid", 2)]),
            ["first", "q0", "mid", "q1", "q2", "last"]
        );
        // The tab before `a` is gone: `a` still stands before `q1`.
        assert_eq!(placed(2, &[0], &[("a", 1)]), ["a", "q1"]);
        assert_eq!(placed(2, &[0, 1], &[("a", 2)]), ["a"]);
        // Points and documents between one another.
        assert_eq!(
            placed(
                1,
                &[],
                &[("b", 3), ("shop.orders", 0), ("shop.old", 4), ("a", 2)]
            ),
            ["shop.orders", "q0", "a", "b", "shop.old"]
        );
    }

    /// A file written by hand or by an older build: every tab still opens, once.
    #[test]
    fn places_that_make_no_sense_lose_no_tab() {
        assert_eq!(
            placed(2, &[], &[("a", 1), ("b", 1), ("far", usize::MAX)]),
            ["q0", "a", "b", "q1", "far"]
        );
        assert_eq!(placed(1, &[], &[("a", 0), ("b", 0)]), ["a", "b", "q0"]);
    }
}
