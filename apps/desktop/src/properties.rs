//! Properties of a table tab: a header, the list of seven parts and the part picked, all read-only.
//! Each read comes back on its own: a part that fails or that the server keeps from the account
//! says so in its place, and the others still show. The DDL part shows the statement that makes the
//! table.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Local;
use gpui_kit::assets::IconName;
use gpui_kit::base::ObservedElement;
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{
    Disableable as _, FocusableExt as _, Icon, Sizable as _, Size, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{
    Column, DbKind, Error, MetadataLimit, Reference, RelationDetails, RelationKind,
    RelationProperties, TriggerInfo, Value,
};
use qd_engine::{Metadata, Node, ResultBuffer};
use qd_store::{ConnectionId, PropertiesPart, SavedConnection};
use rust_i18n::t;

use crate::bridge::EngineBridge;
use crate::catalogs::Catalogs;
use crate::connect;
use crate::connection_dialog::Kind;
use crate::find_bar::FindBar;
use crate::grid::{self, Pick, ResultGrid};
use crate::highlight;
use crate::result;
use crate::result_find::ResultFind;
use crate::result_view::GRID_CONTEXT;
use crate::table_parts::{self, Listing, PARTS, Target};
use crate::theme::{self, ICON_SM, TEXT, TEXT_SM, color, tokens};
use crate::tree;
use crate::ui;
use crate::ui::Tone;
use crate::window::MainWindow;
use crate::{CopyCells, Find, FindNext, FindPrevious, FollowForeignKey};

/// A part waits this long before its spinner shows.
pub(crate) const SPIN_AFTER: Duration = Duration::from_millis(300);
const NAV_WIDTH: f32 = 168.;
/// The header of a part's grid.
const PART_HEADER: f32 = 32.;
const DEFINITION_HEIGHT: f32 = 120.;

/// Why what was read may no longer match its connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stale {
    Changed,
    Deleted,
}

/// One read of the core: details, references, triggers, properties, DDL.
enum Read<T> {
    NotAsked,
    Waiting(Instant),
    Ready(Arc<T>),
    /// The table or view no longer exists.
    Gone,
    Failed(SharedString),
}

impl<T> Read<T> {
    fn ready(&self) -> Option<&Arc<T>> {
        match self {
            Read::Ready(value) => Some(value),
            _ => None,
        }
    }

    fn is_waiting(&self) -> bool {
        matches!(self, Read::Waiting(_))
    }
}

/// A part's grid, and what its rows lead to.
struct PartGrid {
    table: Entity<TableState<ResultGrid>>,
    listing: Listing,
    find: Option<Entity<ResultFind>>,
    _events: Subscription,
}

pub struct Properties {
    namespace: String,
    relation: String,
    kind: RelationKind,
    part: PropertiesPart,
    /// The connection as last read: Retry, Read Again and the DDL read on it.
    saved: Option<SavedConnection>,
    connection: Option<ConnectionId>,
    db: DbKind,
    product: String,
    details: Read<RelationDetails>,
    references: Read<Vec<Reference>>,
    triggers: Read<Vec<TriggerInfo>>,
    about: Read<RelationProperties>,
    ddl: Read<String>,
    /// "20:41".
    read_at: Option<String>,
    stale: Option<Stale>,
    grids: HashMap<PropertiesPart, PartGrid>,
    /// A row the tree asked for, picked once its part has rows.
    pick: Option<(PropertiesPart, String)>,
    editor: Entity<EditorState>,
    find: Entity<FindBar>,
    focus: FocusHandle,
    metadata: Option<Metadata>,
    _watch: Option<Task<()>>,
    reads: Vec<Task<()>>,
    _spin: Option<Task<()>>,
}

impl Properties {
    pub fn new(
        namespace: String,
        relation: String,
        kind: RelationKind,
        part: PropertiesPart,
        db: DbKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(true)
                .language(highlight::language(db));
            editor.set_highlighter_factory(highlight::factory(), cx);
            editor
        });
        // Read-only: Find without Replace.
        let find = cx.new(|cx| FindBar::new(editor.clone(), false, window, cx));
        Self {
            namespace,
            relation,
            kind,
            part,
            saved: None,
            connection: None,
            db,
            product: String::new(),
            details: Read::NotAsked,
            references: Read::NotAsked,
            triggers: Read::NotAsked,
            about: Read::NotAsked,
            ddl: Read::NotAsked,
            read_at: None,
            stale: None,
            grids: HashMap::new(),
            pick: None,
            editor,
            find,
            focus: cx.focus_handle(),
            metadata: None,
            _watch: None,
            reads: Vec::new(),
            _spin: None,
        }
    }

    pub fn part(&self) -> PropertiesPart {
        self.part
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    pub fn editor(&self) -> &Entity<EditorState> {
        &self.editor
    }

    pub fn find_bar(&self) -> &Entity<FindBar> {
        &self.find
    }

    /// Asked to read at least once.
    pub fn started(&self) -> bool {
        self.saved.is_some()
    }

    pub fn is_reading(&self) -> bool {
        self.details.is_waiting()
            || self.references.is_waiting()
            || self.triggers.is_waiting()
            || self.about.is_waiting()
            || self.ddl.is_waiting()
    }

    pub fn stale(&self) -> Option<Stale> {
        self.stale
    }

    pub fn stale_deleted(&self) -> bool {
        self.stale == Some(Stale::Deleted)
    }

    pub fn read_at(&self) -> Option<&str> {
        self.read_at.as_deref()
    }

    /// The connection was disconnected and its cache closed: the changes of the cache it has
    /// now are followed.
    pub fn catalog_closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = self.saved.clone() else {
            return;
        };
        if self.metadata.is_none() || self.stale.is_some() {
            return;
        }
        let metadata = Catalogs::of(&saved, cx);
        self.metadata = Some(metadata.clone());
        self.watch(metadata, window, cx);
    }

    pub fn mark(&mut self, stale: Stale, cx: &mut Context<Self>) {
        self.stale = Some(stale);
        cx.notify();
    }

    pub fn ddl_text(&self) -> Option<Arc<String>> {
        self.ddl.ready().cloned()
    }

    /// The part to show; the DDL is read the first time it shows.
    pub fn set_part(&mut self, part: PropertiesPart, window: &mut Window, cx: &mut Context<Self>) {
        self.part = part;
        if part == PropertiesPart::Ddl
            && matches!(self.ddl, Read::NotAsked)
            && let Some(saved) = self.saved.clone()
        {
            self.read_ddl(saved, window, cx);
        }
        cx.notify();
    }

    /// The row the tree asked for (a column, a key, an index, a trigger), once its part has
    /// rows.
    pub fn pick(&mut self, part: PropertiesPart, id: String, cx: &mut Context<Self>) {
        self.pick = Some((part, id));
        self.apply_pick(cx);
    }

    fn apply_pick(&mut self, cx: &mut Context<Self>) {
        let Some((part, id)) = &self.pick else {
            return;
        };
        let Some(grid) = self.grids.get(part) else {
            return;
        };
        if let Some(row) = grid.listing.row_of(id) {
            grid.table.update(cx, |table, cx| {
                table.set_selected_row(row, cx);
                table.scroll_to_row(row, cx);
            });
        }
        self.pick = None;
        cx.notify();
    }

    /// The first read, from opening the tab or Load; later ones are Read Again.
    pub fn ensure_read(
        &mut self,
        saved: SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.started() {
            self.read(saved, false, window, cx);
        }
    }

    /// Reads every part again on `saved` as it is now. `again`: the cache of the relation is
    /// read again too (Read Again, Refresh of the table).
    pub fn read(
        &mut self,
        saved: SavedConnection,
        again: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(db) = saved.config.kind.sql() else {
            return;
        };
        self.stale = None;
        self.connection = Some(saved.id);
        self.db = db;
        self.product = Kind::of(&saved).name().to_string();
        self.saved = Some(saved.clone());
        let now = Instant::now();
        self.details = Read::Waiting(now);
        self.references = Read::Waiting(now);
        self.triggers = Read::Waiting(now);
        self.about = Read::Waiting(now);
        let ddl = self.part == PropertiesPart::Ddl || !matches!(self.ddl, Read::NotAsked);
        if ddl {
            self.ddl = Read::Waiting(now);
        }
        self.reads.clear();
        self.spin(cx);
        let metadata = Catalogs::of(&saved, cx);
        let connecting = connect::connect_metadata(saved.clone(), metadata.clone(), cx);
        let runtime = cx.global::<EngineBridge>().runtime();
        let lock = tree::lock_product(saved.config.kind, &self.product).map(str::to_owned);
        let (ns, rel) = (self.namespace.clone(), self.relation.clone());
        self.metadata = Some(metadata.clone());
        let task = cx.spawn_in(window, async move |this, cx| {
            if let Err(failure) = connecting.await {
                let reason: SharedString =
                    t!("connection.not_connected", reason = failure.reason).into();
                let _ = this.update(cx, |this, cx| this.failed_all(reason, cx));
                return;
            }
            if again {
                let (metadata, ns, rel) = (metadata.clone(), ns.clone(), rel.clone());
                let _ = runtime
                    .spawn(async move {
                        metadata
                            .refresh(Node::Relation {
                                namespace: ns,
                                relation: rel,
                            })
                            .await
                    })
                    .await;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.watch(metadata, window, cx);
                this.read_each(lock, ddl, window, cx);
            });
        });
        self.reads.push(task);
        cx.notify();
    }

    fn failed_all(&mut self, reason: SharedString, cx: &mut Context<Self>) {
        for read in [
            &mut self.details as &mut dyn Failing,
            &mut self.references,
            &mut self.triggers,
            &mut self.about,
            &mut self.ddl,
        ] {
            read.fail(reason.clone());
        }
        self.grids.clear();
        cx.notify();
    }

    /// The four reads of the cache, each on its own; the DDL with them when it was shown.
    fn read_each(
        &mut self,
        lock: Option<String>,
        ddl: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(metadata) = self.metadata.clone() else {
            return;
        };
        let runtime = cx.global::<EngineBridge>().runtime();
        let (ns, rel) = (self.namespace.clone(), self.relation.clone());
        macro_rules! read {
            ($method:ident, $show:ident) => {{
                let (metadata, ns, rel, lock) =
                    (metadata.clone(), ns.clone(), rel.clone(), lock.clone());
                let reading = runtime.spawn(async move { metadata.$method(&ns, &rel).await });
                self.reads.push(cx.spawn_in(window, async move |this, cx| {
                    let read = match reading.await {
                        Ok(Ok(Some(value))) => Read::Ready(value),
                        Ok(Ok(None)) => Read::Gone,
                        Ok(Err(error)) => Read::Failed(failure(&error, lock.as_deref())),
                        Err(_) => Read::Failed(t!("connection.engine_stopped").into()),
                    };
                    let _ = this.update_in(cx, |this, window, cx| this.$show(read, window, cx));
                }));
            }};
        }
        read!(details, show_details);
        read!(references, show_references);
        read!(triggers, show_triggers);
        read!(properties, show_about);
        if ddl && let Some(saved) = self.saved.clone() {
            self.read_ddl(saved, window, cx);
        }
    }

    fn read_ddl(&mut self, saved: SavedConnection, window: &mut Window, cx: &mut Context<Self>) {
        self.ddl = Read::Waiting(Instant::now());
        self.spin(cx);
        let metadata = Catalogs::of(&saved, cx);
        let connecting = connect::connect_metadata(saved.clone(), metadata.clone(), cx);
        let runtime = cx.global::<EngineBridge>().runtime();
        let lock = tree::lock_product(saved.config.kind, &self.product).map(str::to_owned);
        let (ns, rel) = (self.namespace.clone(), self.relation.clone());
        self.reads.push(cx.spawn_in(window, async move |this, cx| {
            let read = match connecting.await {
                Err(failure) => {
                    Read::Failed(t!("connection.not_connected", reason = failure.reason).into())
                }
                Ok(()) => match runtime
                    .spawn(async move { metadata.ddl(&ns, &rel).await })
                    .await
                {
                    Ok(Ok(Some(ddl))) => Read::Ready(Arc::new(ddl)),
                    Ok(Ok(None)) => Read::Gone,
                    Ok(Err(error)) => Read::Failed(failure(&error, lock.as_deref())),
                    Err(_) => Read::Failed(t!("connection.engine_stopped").into()),
                },
            };
            let _ = this.update_in(cx, |this, window, cx| this.show_ddl(read, window, cx));
        }));
    }

    /// Retry of a part that failed. The cache keeps a failed read, so the relation's cache is
    /// read again with it.
    fn retry(&mut self, part: PropertiesPart, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = self.saved.clone() else {
            return;
        };
        if part == PropertiesPart::Ddl {
            self.read_ddl(saved, window, cx);
        } else {
            self.read(saved, true, window, cx);
        }
    }

    /// After a statement that changes the schema, or a Refresh in the tree, the cache forgets the
    /// relation: what was read is read again.
    fn watch(&mut self, metadata: Metadata, window: &mut Window, cx: &mut Context<Self>) {
        let mut changes = metadata.changes();
        self._watch = Some(cx.spawn_in(window, async move |this, cx| {
            while changes.changed().await.is_ok() {
                if this
                    .update_in(cx, |this, window, cx| this.cache_changed(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn cache_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(metadata) = &self.metadata else {
            return;
        };
        if self.is_reading() || self.stale.is_some() {
            return;
        }
        let catalog = metadata.snapshot();
        let (ns, rel) = (self.namespace.as_str(), self.relation.as_str());
        let forgotten = [
            self.details.ready().is_some() && catalog.details(ns, rel).loaded().is_none(),
            self.references.ready().is_some() && catalog.references(ns, rel).loaded().is_none(),
            self.triggers.ready().is_some() && catalog.triggers(ns, rel).loaded().is_none(),
            self.about.ready().is_some() && catalog.properties(ns, rel).loaded().is_none(),
        ];
        if forgotten.contains(&true)
            && let Some(saved) = self.saved.clone()
        {
            self.read(saved, false, window, cx);
        }
    }

    fn spin(&mut self, cx: &mut Context<Self>) {
        self._spin = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SPIN_AFTER).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
    }

    fn read_done(&mut self) {
        if !self.is_reading() {
            self.read_at = Some(Local::now().format("%H:%M").to_string());
        }
    }

    fn limits(&self) -> Vec<MetadataLimit> {
        self.about
            .ready()
            .map_or_else(Vec::new, |about| about.limits.clone())
    }

    fn show_details(
        &mut self,
        read: Read<RelationDetails>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.details = read;
        self.rebuild(
            &[
                PropertiesPart::Columns,
                PropertiesPart::Constraints,
                PropertiesPart::ForeignKeys,
                PropertiesPart::Indexes,
            ],
            window,
            cx,
        );
    }

    fn show_references(
        &mut self,
        read: Read<Vec<Reference>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.references = read;
        self.rebuild(&[PropertiesPart::References], window, cx);
    }

    fn show_triggers(
        &mut self,
        read: Read<Vec<TriggerInfo>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.triggers = read;
        self.rebuild(&[PropertiesPart::Triggers], window, cx);
    }

    /// The limits say which cells are kept from the account: every part is drawn again.
    fn show_about(
        &mut self,
        read: Read<RelationProperties>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.about = read;
        self.rebuild(&PARTS, window, cx);
    }

    fn show_ddl(&mut self, read: Read<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Read::Ready(ddl) = &read {
            self.editor.update(cx, |editor, cx| {
                editor.set_value(ddl.as_str().to_owned(), window, cx);
                editor.set_selected_range(0..0, cx);
            });
        }
        self.ddl = read;
        self.read_done();
        cx.notify();
    }

    /// The grids of `parts` from what is read now; a grid keeps its place when its rows did not
    /// change.
    fn rebuild(&mut self, parts: &[PropertiesPart], window: &mut Window, cx: &mut Context<Self>) {
        let limits = self.limits();
        for part in parts {
            let listing = self.listing(*part, &limits);
            let same = match (&listing, self.grids.get(part)) {
                (Some(listing), Some(grid)) => grid_holds(grid, listing, cx),
                _ => false,
            };
            if same {
                continue;
            }
            match listing {
                Some(listing) => {
                    let grid = self.grid(*part, listing, window, cx);
                    self.grids.insert(*part, grid);
                }
                None => {
                    self.grids.remove(part);
                }
            }
        }
        self.read_done();
        self.apply_pick(cx);
        cx.notify();
    }

    fn listing(&self, part: PropertiesPart, limits: &[MetadataLimit]) -> Option<Listing> {
        let db = self.db;
        Some(match part {
            PropertiesPart::Columns => table_parts::columns(self.details.ready()?, db, limits),
            PropertiesPart::Constraints => {
                table_parts::constraints(self.details.ready()?, db, limits)
            }
            PropertiesPart::ForeignKeys => {
                table_parts::foreign_keys(self.details.ready()?, db, limits)
            }
            PropertiesPart::Indexes => table_parts::indexes(self.details.ready()?),
            PropertiesPart::References => table_parts::references(self.references.ready()?, limits),
            PropertiesPart::Triggers => table_parts::triggers(self.triggers.ready()?),
            PropertiesPart::Ddl => return None,
        })
    }

    fn grid(
        &mut self,
        part: PropertiesPart,
        mut listing: Listing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PartGrid {
        let rows = std::mem::take(&mut listing.rows);
        let links = match part {
            PropertiesPart::ForeignKeys => vec![2],
            PropertiesPart::References => vec![0],
            _ => Vec::new(),
        };
        let look = grid::Listing {
            dim: listing.dim.clone(),
            links,
            ..grid::Listing::default()
        };
        let table = listing_table(&listing.columns, rows, look, window, cx);
        let events = cx.subscribe_in(
            &table,
            window,
            move |this: &mut Self, table, event: &TableEvent, _, cx| {
                follow_listing(table, event, cx);
                if let TableEvent::DoubleClickedCell(row, _) | TableEvent::DoubleClickedRow(row) =
                    event
                    && let Some(target) = this.target_at(part, *row)
                {
                    cx.emit(PropertiesEvent::Open(target));
                }
                cx.notify();
            },
        );
        PartGrid {
            table,
            listing,
            find: None,
            _events: events,
        }
    }

    fn target_at(&self, part: PropertiesPart, row: usize) -> Option<Target> {
        self.grids.get(&part)?.listing.targets.get(row)?.clone()
    }

    fn selected_row(&self, cx: &App) -> Option<usize> {
        let table = self.grids.get(&self.part)?.table.read(cx);
        table
            .selected_row()
            .or_else(|| table.selected_cell().map(|(row, _)| row))
            .or_else(|| table.delegate().selected_rows().first().copied())
    }

    /// `⌘↓` in Foreign Keys or References: the table of the row picked.
    pub fn picked_target(&self, cx: &App) -> Option<Target> {
        self.target_at(self.part, self.selected_row(cx)?)
    }

    /// The grid of the part shown.
    pub fn shown_table(&self) -> Option<Entity<TableState<ResultGrid>>> {
        Some(self.grids.get(&self.part)?.table.clone())
    }

    pub fn copy_text(&self, headers: bool, menu: bool, cx: &App) -> Option<(String, Pick)> {
        let table = self.grids.get(&self.part)?.table.read(cx);
        let pick = ResultGrid::pick(table, menu)?;
        Some((table.delegate().copy_text(&pick, headers), pick))
    }

    pub fn result_find(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ResultFind>> {
        let grid = self.grids.get_mut(&self.part)?;
        let table = grid.table.clone();
        Some(
            grid.find
                .get_or_insert_with(|| cx.new(|cx| ResultFind::new(table, window, cx)))
                .clone(),
        )
    }

    pub fn shown_find(&self, cx: &App) -> Option<Entity<ResultFind>> {
        self.grids
            .get(&self.part)?
            .find
            .clone()
            .filter(|find| find.read(cx).is_open())
    }

    fn count(&self, part: PropertiesPart) -> Option<usize> {
        match part {
            PropertiesPart::Ddl => None,
            PropertiesPart::References => Some(self.references.ready()?.len()),
            PropertiesPart::Triggers => Some(self.triggers.ready()?.len()),
            _ => {
                let details = self.details.ready()?;
                Some(match part {
                    PropertiesPart::Columns => details.columns.len(),
                    PropertiesPart::Indexes => details.indexes.len(),
                    PropertiesPart::ForeignKeys => details
                        .keys
                        .iter()
                        .filter(|key| matches!(key.kind, qd_core::KeyKind::Foreign { .. }))
                        .count(),
                    _ => details
                        .keys
                        .iter()
                        .filter(|key| !matches!(key.kind, qd_core::KeyKind::Foreign { .. }))
                        .count(),
                })
            }
        }
    }

    /// The parts the list shows: a view's parts with nothing in them are left out.
    pub fn parts(&self) -> Vec<PropertiesPart> {
        PARTS
            .into_iter()
            .filter(|part| table_parts::shows(*part, self.kind, self.count(*part)))
            .collect()
    }

    /// What a part shows: its rows, or why there are none yet.
    fn state(&self, part: PropertiesPart) -> PartState {
        let read_state = |read: State<'_>| match read {
            State::NotAsked | State::Waiting(_) => None,
            State::Gone => Some(PartState::Gone),
            State::Failed(text) => Some(PartState::Failed(text.clone())),
            State::Ready => Some(PartState::Ready),
        };
        let waiting = |since: Option<Instant>| PartState::Waiting(since);
        let source = match part {
            PropertiesPart::Columns
            | PropertiesPart::Constraints
            | PropertiesPart::ForeignKeys
            | PropertiesPart::Indexes => State::of(&self.details),
            PropertiesPart::References => State::of(&self.references),
            PropertiesPart::Triggers => State::of(&self.triggers),
            PropertiesPart::Ddl => State::of(&self.ddl),
        };
        let since = source.since();
        read_state(source).unwrap_or_else(|| waiting(since))
    }
}

/// [`Read`] without its value, to say what a part shows.
enum State<'a> {
    NotAsked,
    Waiting(Instant),
    Ready,
    Gone,
    Failed(&'a SharedString),
}

impl<'a> State<'a> {
    fn of<T>(read: &'a Read<T>) -> Self {
        match read {
            Read::NotAsked => State::NotAsked,
            Read::Waiting(since) => State::Waiting(*since),
            Read::Ready(_) => State::Ready,
            Read::Gone => State::Gone,
            Read::Failed(text) => State::Failed(text),
        }
    }

    fn since(&self) -> Option<Instant> {
        match self {
            State::Waiting(since) => Some(*since),
            _ => None,
        }
    }
}

enum PartState {
    Waiting(Option<Instant>),
    Ready,
    Gone,
    Failed(SharedString),
}

trait Failing {
    fn fail(&mut self, reason: SharedString);
}

impl<T> Failing for Read<T> {
    fn fail(&mut self, reason: SharedString) {
        if !matches!(self, Read::NotAsked) {
            *self = Read::Failed(reason);
        }
    }
}

fn failure(error: &Error, lock: Option<&str>) -> SharedString {
    connect::reason(tree::error_text(error, lock))
}

/// The grid already shows these rows: a read again that found the same keeps its place.
fn grid_holds(grid: &PartGrid, listing: &Listing, cx: &App) -> bool {
    let Some(buffer) = grid.table.read(cx).delegate().buffer() else {
        return false;
    };
    let rows = buffer.rows(0..buffer.len());
    grid.listing.ids == listing.ids
        && grid.listing.columns == listing.columns
        && rows.len() == listing.rows.len()
        && rows.iter().zip(&listing.rows).all(|(a, b)| a == b)
        && grid.listing.dim == listing.dim
        && grid.listing.definitions == listing.definitions
}

/// The read-only grid of a part: its heads do nothing.
pub(crate) fn listing_table<T: 'static>(
    columns: &[String],
    rows: Vec<Vec<Value>>,
    look: grid::Listing,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Entity<TableState<ResultGrid>> {
    let columns = columns
        .iter()
        .map(|name| Column {
            name: name.clone(),
            type_name: String::new(),
            nullable: None,
            origin: None,
        })
        .collect();
    let buffer = Arc::new(ResultBuffer::filled(columns, rows));
    cx.new(|cx| {
        TableState::new(ResultGrid::listing(buffer, look), window, cx)
            .cell_selectable(true)
            .row_selectable(true)
            .row_header(false)
            .select_on_modifier_click(false)
            .col_movable(false)
            .col_selectable(false)
            .sortable(false)
            .loop_selection(false)
    })
}

pub(crate) fn follow_listing(
    table: &Entity<TableState<ResultGrid>>,
    event: &TableEvent,
    cx: &mut App,
) {
    table.update(cx, |table, cx| {
        result::follow_table(event, table);
        let picked = match event {
            TableEvent::SelectCell(row, col) => Some(Some((*row, *col))),
            TableEvent::SelectRow(_) | TableEvent::SelectColumn(_) | TableEvent::ClearSelection => {
                Some(None)
            }
            _ => None,
        };
        if let (Some(picked), Some(listing)) = (picked, table.delegate_mut().listing.as_mut()) {
            listing.picked = picked;
        }
        cx.notify();
    });
}

pub enum PropertiesEvent {
    /// A double-click on a foreign key or a reference: the other table's tab.
    Open(Target),
}

impl EventEmitter<PropertiesEvent> for Properties {}

fn part_icon(part: PropertiesPart) -> IconName {
    match part {
        PropertiesPart::Columns => IconName::Columns3,
        PropertiesPart::Constraints => IconName::KeyRound,
        PropertiesPart::ForeignKeys => IconName::Link,
        PropertiesPart::References => IconName::CornerDownRight,
        PropertiesPart::Indexes => IconName::ListOrdered,
        PropertiesPart::Triggers => IconName::Zap,
        PropertiesPart::Ddl => IconName::FileCode,
    }
}

fn part_id(part: PropertiesPart) -> &'static str {
    match part {
        PropertiesPart::Columns => "part-columns",
        PropertiesPart::Constraints => "part-constraints",
        PropertiesPart::ForeignKeys => "part-foreign-keys",
        PropertiesPart::References => "part-references",
        PropertiesPart::Indexes => "part-indexes",
        PropertiesPart::Triggers => "part-triggers",
        PropertiesPart::Ddl => "part-ddl",
    }
}

fn what(part: PropertiesPart, relation: &str) -> String {
    match part {
        PropertiesPart::Columns => t!("properties.what.columns", relation = relation),
        PropertiesPart::Constraints => t!("properties.what.constraints", relation = relation),
        PropertiesPart::ForeignKeys => t!("properties.what.foreign_keys", relation = relation),
        PropertiesPart::References => t!("properties.what.references", relation = relation),
        PropertiesPart::Indexes => t!("properties.what.indexes", relation = relation),
        PropertiesPart::Triggers => t!("properties.what.triggers", relation = relation),
        PropertiesPart::Ddl => t!("properties.what.ddl", relation = relation),
    }
    .into_owned()
}

fn none(part: PropertiesPart, relation: &str) -> String {
    match part {
        PropertiesPart::Columns => t!("properties.none.columns"),
        PropertiesPart::Constraints => t!("properties.none.constraints"),
        PropertiesPart::ForeignKeys => t!("properties.none.foreign_keys"),
        PropertiesPart::References => t!("properties.none.references", relation = relation),
        PropertiesPart::Indexes => t!("properties.none.indexes"),
        PropertiesPart::Triggers | PropertiesPart::Ddl => t!("properties.none.triggers"),
    }
    .into_owned()
}

/// The page of Properties under the strip of a table tab.
pub fn render(properties: &Entity<Properties>, cx: &Context<MainWindow>) -> AnyElement {
    let tokens = tokens(cx);
    let this = properties.read(cx);
    let relation = this.relation.clone();
    let header = table_parts::header(
        &this.namespace,
        &this.relation,
        this.kind,
        this.about.ready().map(Arc::as_ref),
        this.db,
    );
    let facts: AnyElement = match &this.about {
        Read::Ready(_) => {
            let line = facts_line(header.facts.clone());
            match &header.why {
                Some(why) => ui::tooltip::around(
                    "properties-facts-tip",
                    line,
                    ui::tooltip::Tooltip::new("properties-facts-tooltip", why.clone()),
                )
                .into_any_element(),
                None => line.into_any_element(),
            }
        }
        Read::Failed(reason) => div()
            .id("properties-facts")
            .test_support()
            .aria_label(reason.clone())
            .text_color(color(tokens.err))
            .child(reason.clone())
            .into_any_element(),
        _ => div().id("properties-facts").child("").into_any_element(),
    };
    let head = head(
        relation_icon(this.kind),
        header.title.clone(),
        header.kind.clone(),
        facts,
        cx,
    )
    .when_some(header.comment.clone(), |this, comment| {
        this.child(
            div()
                .id("properties-comment")
                .test_support()
                .aria_label(SharedString::from(comment.clone()))
                .text_size(px(TEXT_SM))
                .child(comment),
        )
    });

    let stale = this.stale.map(|stale| match stale {
        Stale::Changed => ui::message::plain(
            "properties-stale",
            Tone::Info,
            t!("properties.changed").into(),
            cx,
        ),
        Stale::Deleted => ui::message::plain(
            "properties-stale",
            Tone::Warn,
            t!(
                "table.deleted",
                name = this
                    .saved
                    .as_ref()
                    .map(|saved| saved.name.clone())
                    .unwrap_or_default()
            )
            .into(),
            cx,
        ),
    });

    let gone = matches!(this.details, Read::Gone);
    let shown = this.part;
    let parts = this.parts();
    let mut nav = nav(cx);
    for part in parts {
        let on = part == shown;
        let count = this.count(part);
        let locked = part == PropertiesPart::Triggers
            && count == Some(0)
            && this
                .limits()
                .contains(&MetadataLimit::TriggersNeedPrivilege);
        let failed = matches!(this.state(part), PartState::Failed(_));
        let name: SharedString = table_parts::part_name(part).into();
        let label: SharedString = match count {
            _ if locked => format!("{name} · {}", t!("tree.locked")).into(),
            Some(count) => format!("{name} {count}").into(),
            None => name.clone(),
        };
        let properties = properties.clone();
        nav = nav.child(
            nav_item(part_id(part), part_icon(part), name, label, on, cx)
                .when(locked, |this| {
                    this.child(
                        Icon::new(IconName::Lock)
                            .size(px(ICON_SM))
                            .text_color(color(tokens.fg2)),
                    )
                })
                .when(failed, |this| {
                    this.child(
                        Icon::new(IconName::CircleX)
                            .size(px(ICON_SM))
                            .text_color(color(tokens.err)),
                    )
                })
                .when_some(count.filter(|_| !locked), |this, count| {
                    this.child(nav_count(count, cx))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_part(&properties, part, window, cx)
                })),
        );
    }

    let pane = if gone {
        ui::empty::empty(
            "properties-gone",
            t!(
                "properties.gone",
                relation = format!("{}.{}", this.namespace, this.relation),
                name = this
                    .saved
                    .as_ref()
                    .map(|saved| saved.name.clone())
                    .unwrap_or_default()
            ),
            None,
            cx,
        )
        .into_any_element()
    } else {
        pane(properties, this, shown, &relation, cx)
    };

    frame("properties", &this.focus, cx)
        .child(head)
        .children(stale)
        .child(split(nav, pane))
        .into_any_element()
}

/// The page of Properties, of a table or a collection: its header, lines about the read, then the
/// list of parts with the part shown beside it.
pub(crate) fn frame(
    id: &'static str,
    focus: &FocusHandle,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    v_flex()
        .id(id)
        .test_support()
        .track_focus(focus)
        .size_full()
        .min_h_0()
        .bg(color(tokens(cx).bg))
}

pub(crate) fn split(nav: impl IntoElement, pane: impl IntoElement) -> impl IntoElement {
    h_flex()
        .flex_1()
        .min_h_0()
        .items_stretch()
        .child(nav)
        .child(v_flex().flex_1().min_w_0().h_full().child(pane))
}

pub(crate) fn head(
    icon: IconName,
    title: impl Into<SharedString>,
    kind: String,
    facts: AnyElement,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let tokens = tokens(cx);
    let title: SharedString = title.into();
    v_flex()
        .id("properties-header")
        .test_support()
        .flex_none()
        .gap(px(4.))
        .px(px(16.))
        .py(px(10.))
        .border_b_1()
        .border_color(color(tokens.line))
        .child(
            h_flex()
                .gap(px(8.))
                .text_size(px(TEXT + 2.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(
                    Icon::new(icon)
                        .size(px(ICON_SM + 2.))
                        .text_color(color(tokens.fg2)),
                )
                .child(
                    div()
                        .id("properties-title")
                        .test_support()
                        .aria_label(title.clone())
                        .child(title),
                )
                .child(tag(kind, cx)),
        )
        .child(
            div()
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.fg2))
                .child(facts),
        )
}

pub(crate) fn facts_line(facts: String) -> ObservedElement<Stateful<Div>> {
    let facts: SharedString = facts.into();
    div()
        .id("properties-facts")
        .test_support()
        .aria_label(facts.clone())
        .min_w_0()
        .truncate()
        .child(facts)
}

/// The list of parts.
pub(crate) fn nav(cx: &App) -> ObservedElement<Stateful<Div>> {
    let tokens = tokens(cx);
    v_flex()
        .id("properties-parts")
        .test_support()
        .flex_none()
        .w(px(NAV_WIDTH))
        .h_full()
        .py(px(6.))
        .bg(color(tokens.panel))
        .border_r_1()
        .border_color(color(tokens.line))
}

pub(crate) fn nav_item(
    id: &'static str,
    icon: IconName,
    name: SharedString,
    label: SharedString,
    on: bool,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let tokens = tokens(cx);
    h_flex()
        .id(id)
        .test_support()
        .aria_label(label)
        .aria_selected(on)
        .h(px(28.))
        .px(px(12.))
        .gap(px(8.))
        .text_size(px(TEXT))
        .cursor_pointer()
        .when(on, |this| {
            this.bg(color(tokens.sel)).font_weight(FontWeight::MEDIUM)
        })
        .when(!on, |this| {
            this.hover(|style| style.bg(color(tokens.hover)))
        })
        .child(
            Icon::new(icon)
                .size(px(ICON_SM))
                .text_color(color(tokens.fg2)),
        )
        .child(div().flex_1().min_w_0().truncate().child(name))
}

pub(crate) fn nav_count(count: usize, cx: &App) -> impl IntoElement + use<> {
    div()
        .text_size(px(TEXT_SM))
        .text_color(color(tokens(cx).fg2))
        .child(tree::count_text(count))
}

fn relation_icon(kind: RelationKind) -> IconName {
    match kind {
        RelationKind::Table | RelationKind::ForeignTable => IconName::Table2,
        RelationKind::View | RelationKind::MaterializedView => IconName::Eye,
    }
}

fn tag(text: String, cx: &App) -> impl IntoElement {
    let tokens = tokens(cx);
    div()
        .px(px(6.))
        .border_1()
        .border_color(color(tokens.edge))
        .text_size(px(TEXT_SM))
        .font_weight(FontWeight::NORMAL)
        .text_color(color(tokens.fg2))
        .child(text)
}

/// The part shown: its head, the lock of what the account cannot see, then its rows or why
/// there are none.
fn pane(
    properties: &Entity<Properties>,
    this: &Properties,
    part: PropertiesPart,
    relation: &str,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let count = this.count(part);
    let note = count.map(|count| match part {
        PropertiesPart::References => format!(
            "{} · {}",
            tree::count_text(count),
            t!("properties.references_note", relation = relation)
        ),
        _ => tree::count_text(count),
    });
    let mut head = part_head(table_parts::part_name(part), note, cx);
    if part == PropertiesPart::Ddl {
        head = head.child(
            ui::button::small("ddl-copy", t!("properties.copy_to_new_tab"))
                .outline()
                .icon(Icon::new(IconName::FileCode))
                .disabled(this.ddl.ready().is_none())
                .on_click(cx.listener(|this, _, window, cx| this.copy_ddl(window, cx))),
        );
    }
    let limits = this.limits();
    let note = table_parts::limit_note(part, &limits, &this.product, relation)
        .map(|text| ui::message::rich("part-note", Tone::Info, Some(IconName::Lock), &text, cx));
    let body = match this.state(part) {
        PartState::Waiting(since) => {
            if since.is_some_and(|since| since.elapsed() >= SPIN_AFTER) {
                ui::empty::waiting(
                    "part-reading",
                    t!("properties.reading", what = what(part, relation)),
                    cx,
                )
                .into_any_element()
            } else {
                div().into_any_element()
            }
        }
        PartState::Failed(reason) => {
            let properties = properties.clone();
            ui::message::with_fix(
                "part-error",
                Tone::Err,
                None,
                t!(
                    "properties.failed",
                    what = what(part, relation),
                    reason = reason
                )
                .into(),
                None,
                Some(
                    ui::button::small("part-retry", t!("properties.retry"))
                        .outline()
                        .on_click(cx.listener(move |_, _, window, cx| {
                            properties
                                .update(cx, |properties, cx| properties.retry(part, window, cx))
                        }))
                        .into_any_element(),
                ),
                cx,
            )
        }
        PartState::Gone => div().into_any_element(),
        PartState::Ready if part == PropertiesPart::Ddl => ddl_body(this, cx),
        PartState::Ready => match this.grids.get(&part) {
            Some(grid) if grid.listing.ids.is_empty() => {
                ui::empty::empty("part-empty", none(part, relation), None, cx).into_any_element()
            }
            Some(grid) => grid_body(grid, part, cx),
            None => div().into_any_element(),
        },
    };
    part_frame(head, note, body)
}

pub(crate) fn part_head(
    name: String,
    note: Option<String>,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let tokens = tokens(cx);
    h_flex()
        .id("part-head")
        .test_support()
        .flex_none()
        .h(px(30.))
        .px(px(12.))
        .gap(px(8.))
        .bg(color(tokens.panel))
        .border_b_1()
        .border_color(color(tokens.line))
        .text_size(px(TEXT_SM))
        .text_color(color(tokens.fg2))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color(tokens.fg))
                .child(name),
        )
        .when_some(note, |this, note| {
            this.child(div().min_w_0().truncate().child(note))
        })
        .child(div().flex_1())
}

/// The part shown, under its head.
pub(crate) fn part_frame(
    head: impl IntoElement,
    note: Option<AnyElement>,
    body: AnyElement,
) -> AnyElement {
    v_flex()
        .id("part")
        .test_support()
        .size_full()
        .min_h_0()
        .child(head)
        .children(note)
        .child(div().flex_1().min_h_0().child(body))
        .into_any_element()
}

/// The rows of a part, with the keys of a grid that is only read.
pub(crate) fn part_grid(
    table: &Entity<TableState<ResultGrid>>,
    cx: &Context<MainWindow>,
) -> ObservedElement<Stateful<Div>> {
    let row = px(theme::grid_row(cx));
    div()
        .id("part-grid")
        .test_support()
        .relative()
        .flex_1()
        .min_h_0()
        .key_context(GRID_CONTEXT)
        .on_action(cx.listener(|this, _: &CopyCells, _, cx| this.copy(cx)))
        .on_action(cx.listener(|this, _: &Find, window, cx| {
            this.find_in_results(true, |find, window, cx| find.show(window, cx), window, cx)
        }))
        .on_action(cx.listener(|this, _: &FindNext, window, cx| {
            this.find_in_results(false, |find, _, cx| find.step(true, cx), window, cx)
        }))
        .on_action(cx.listener(|this, _: &FindPrevious, window, cx| {
            this.find_in_results(false, |find, _, cx| find.step(false, cx), window, cx)
        }))
        .child(
            DataTable::new(table)
                .with_size(Size::Size(row))
                .header_row_height(px(PART_HEADER))
                .stripe(false)
                .bordered(false)
                .focus_ring(false),
        )
        .children(ResultGrid::work_rows(
            table.read(cx),
            px(PART_HEADER),
            row,
            cx,
        ))
}

/// A part's grid, with Find over it and, in Triggers, the definition of the row picked under it.
fn grid_body(grid: &PartGrid, part: PropertiesPart, cx: &Context<MainWindow>) -> AnyElement {
    let tokens = tokens(cx);
    let find = grid.find.clone().filter(|find| find.read(cx).is_open());
    let picked = {
        let table = grid.table.read(cx);
        table
            .selected_row()
            .or_else(|| table.selected_cell().map(|(row, _)| row))
    };
    let definition = picked
        .and_then(|row| grid.listing.definitions.get(row).cloned().flatten())
        .filter(|_| part == PropertiesPart::Triggers);
    v_flex()
        .size_full()
        .children(find)
        .child(part_grid(&grid.table, cx).on_action(
            cx.listener(|this, _: &FollowForeignKey, window, cx| this.follow_key(window, cx)),
        ))
        .when_some(definition, |this, definition| {
            let label: SharedString = t!("properties.definition").into();
            this.child(
                v_flex()
                    .id("trigger-definition")
                    .test_support()
                    .aria_label(SharedString::from(definition.clone()))
                    .flex_none()
                    .h(px(DEFINITION_HEIGHT))
                    .px(px(12.))
                    .py(px(8.))
                    .gap(px(4.))
                    .border_t_1()
                    .border_color(color(tokens.line))
                    .bg(color(tokens.panel))
                    .overflow_y_scroll()
                    .child(
                        div()
                            .text_size(px(TEXT_SM))
                            .text_color(color(tokens.fg2))
                            .child(label),
                    )
                    .child(
                        div()
                            .font_family(theme::code_font(cx))
                            .text_size(px(theme::code_text_sm(cx)))
                            .child(definition),
                    ),
            )
        })
        .into_any_element()
}

/// The DDL in a read-only editor with Find (moved here).
fn ddl_body(this: &Properties, cx: &Context<MainWindow>) -> AnyElement {
    text_body("ddl", &this.editor, &this.find, cx)
}

/// The text of a part in a read-only editor, with Find over it.
pub(crate) fn text_body(
    id: &'static str,
    editor: &Entity<EditorState>,
    find: &Entity<FindBar>,
    cx: &App,
) -> AnyElement {
    let find = find.clone();
    v_flex()
        .id(id)
        .test_support()
        .size_full()
        .when(find.read(cx).is_open(), |this| this.child(find.clone()))
        .child(
            div().flex_1().min_h_0().child(
                Editor::new(editor)
                    .appearance(false)
                    .readonly(true)
                    .h_full()
                    .font_family(theme::code_font(cx))
                    .text_size(px(theme::code_text(cx)))
                    .line_height(px(theme::editor_line(cx))),
            ),
        )
        .into_any_element()
}
