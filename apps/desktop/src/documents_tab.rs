//! The tab of a collection of documents: one a collection, in the group of its connection, kept in
//! the workspace. Its documents come over a connection of its own, and more of them as the grid
//! scrolls; a view is read the same way. Pipeline has its own text, connection and documents, so
//! Data stays as it was while one runs. Properties, over a third one, reads no document.
//!
//! Reopened with the app, the tab waits for Load or `⌘↵`, also when its connection is open.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use qd_core::{
    CollectionKind, CollectionName, DocumentBytes, DocumentCollection, DocumentColumn,
    DocumentIndex, DocumentQuery, DocumentRead, Error,
};
use qd_engine::{DocumentsHandle, MemoryCap, Run, RunState, RunStatus, TabMemory};
use qd_store::{
    ConnectionId, DocumentSort, DocumentsPage, DocumentsRead, DocumentsTab, SavedConnection, TabId,
};
use rust_i18n::t;
use tokio::task::JoinHandle;

use crate::bridge::EngineBridge;
use crate::connect::{self, Opening};
use crate::export_file::Exporting;
use crate::grid::{Pick, ResultGrid, Served};
use crate::history::Recorder;
use crate::pins::PinName;
use crate::properties::SPIN_AFTER;
use crate::reader_export::Exports as _;
use crate::reading::{
    self, Area, Stop, Work, capped_line, failure_text, first_rows, gone_text, lines, problem_line,
    progress, waiting,
};
use crate::result::{count, time};
use crate::result_find::ResultFind;
use crate::result_view::{self, Footer, GridMenu, GridOf, Page, Panel, Table, small_button};
use crate::tab::{RunEnd, SessionView};
use crate::table_tab::STRIP;
use crate::theme::{color, tokens};
use crate::ui::{self, Tone, message};
use crate::window::MainWindow;

mod bulk;
mod columns;
mod edit;
pub(crate) mod export;
mod filter;
mod gone;
mod history;
mod indexes;
mod links;
mod pipeline;
mod properties;
mod sort;

pub use bulk::{
    BulkEnded, Changing, Looked, Looking, RanFilter, SampledCell, documents as documents_said,
};
pub use edit::{Connected, Review, SaveEnded};
use edit::{Saving, Unsettled};
pub(crate) use filter::sentences;

use filter::FilterState;
pub use filter::bar;
use gone::Gone;
pub(crate) use indexes::made as index_made;
pub use indexes::{
    IndexEnded, IndexFacts, IndexesRead, ReviewedDrop, ReviewedIndex, index_age, index_off,
};
use links::Links;
pub use links::{Back, Lead, Link, Listed, Names, name_from, no_ids};
use pipeline::{Pipeline, Ran};
pub use pipeline::{Upto, pane};
use properties::Details;
pub use properties::{Part as PropertiesPart, keys_text, page as properties_page};
use sort::Unindexed;

const PARTS: [DocumentsPage; 3] = [
    DocumentsPage::Data,
    DocumentsPage::Pipeline,
    DocumentsPage::Properties,
];

/// Collections the server keeps for itself, which it does not list.
const OF_THE_SERVER: &str = "system.";

/// What a read asked of the server.
#[derive(Clone, Debug, Default)]
struct Sent {
    /// Of the FILTER field, or of the pipeline.
    text: String,
    /// None for a filter that keeps every document.
    filter: Option<DocumentBytes>,
    order: Vec<DocumentSort>,
    /// Known a moment after the read began.
    unindexed: Option<Unindexed>,
    /// Of a pipeline.
    ran: Option<Ran>,
}

impl Sent {
    /// What the driver is asked, the same each time.
    fn read(&self) -> DocumentRead {
        match &self.ran {
            Some(ran) => DocumentRead::Pipeline(ran.stages.clone()),
            None => DocumentRead::Find {
                filter: self.filter.clone(),
                order: sort::asked_order(&self.order),
            },
        }
    }
}

type Shown = reading::Shown<Sent>;

pub struct DocumentsView {
    record: DocumentsTab,
    /// As the server listed it.
    collection: Option<DocumentCollection>,
    /// The user asked for the documents: the tab was opened from the tree, or Load, `⌘↵`.
    woken: bool,
    /// The connection was deleted: the tab keeps what it read, and the workspace forgets it.
    deleted: bool,
    /// The collection is gone, and the tab has documents of it.
    gone: Option<Gone>,
    /// What both parts may hold together.
    memory: TabMemory,
    data: Part,
    pipeline: Part,
    properties: Part,
    /// The number the server keeps for the whole collection.
    about: Option<u64>,
    _asking: Option<Task<()>>,
    filter: FilterState,
    stages: Pipeline,
    links: Links,
    details: Details,
    exporting: Option<Exporting>,
    /// Of the edits of Data.
    saving: Option<Saving>,
    unsettled: Option<Unsettled>,
    /// The changes of many documents at once.
    bulk: bulk::Bulks,
    indexes: indexes::Indexes,
}

/// A part of the tab that reads: its connection, the read under way and what the last one gave.
#[derive(Default)]
struct Part {
    documents: Option<DocumentsHandle>,
    area: Area,
    work: Option<Work>,
    /// The connection's name, as of the read shown.
    server: String,
    /// More documents the grid asked for as it scrolled.
    more: Option<Work>,
    shown: Option<Shown>,
    _opened: Option<Subscription>,
    problem: Option<Problem>,
    /// Pinned columns, for the documents of the next Run.
    pins: Vec<PinName>,
    /// As the last read found them; none for documents a pipeline made.
    indexes: Vec<DocumentIndex>,
    /// Columns added that the workspace does not keep, unlike those of Data.
    columns: Vec<Vec<String>>,
    /// What the read under way asked.
    sent: Option<Sent>,
    /// A request that gave way to the next read, which waits until it has ended.
    ending: Option<JoinHandle<()>>,
}

/// The line over the grid, or over [`DocumentsView::area`].
#[derive(Clone, Debug, PartialEq)]
pub enum Problem {
    Failed(SharedString),
    /// The grid keeps the documents read before.
    Cancelled(Duration),
    /// The server let go of a result nobody read for a while.
    Dropped,
}

/// How a read ended, for a tab that is not shown.
pub struct Ended(pub RunEnd);

impl EventEmitter<Ended> for DocumentsView {}

/// The filter or the sort changed by a click: the window reads again, as Run does.
pub struct ReadAgain;

impl EventEmitter<ReadAgain> for DocumentsView {}

/// Another part is in front.
pub struct PageShown;

impl EventEmitter<PageShown> for DocumentsView {}

/// What `workspace.json` keeps of the tab changed.
pub struct Changed;

impl EventEmitter<Changed> for DocumentsView {}

impl DocumentsView {
    pub fn new(mut record: DocumentsTab, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // A file written by hand may name no key.
        record.order.retain(|sort| !sort.key.is_empty());
        record.columns.retain(|key| !key.is_empty());
        let part = || Part {
            area: match record.gone {
                true => Area::Gone,
                false => Area::NotLoaded,
            },
            ..Part::default()
        };
        let (data, pipeline, properties) = (part(), part(), part());
        Self {
            filter: FilterState::new(&record.filter, window, cx),
            stages: Pipeline::new(&record.pipeline, window, cx),
            record,
            collection: None,
            woken: false,
            deleted: false,
            gone: None,
            memory: cx.global::<EngineBridge>().engine().tab_memory(),
            data,
            pipeline,
            properties,
            about: None,
            _asking: None,
            links: Links::default(),
            details: Details::default(),
            exporting: None,
            saving: None,
            unsettled: None,
            bulk: bulk::Bulks::default(),
            indexes: indexes::Indexes::default(),
        }
    }

    pub fn id(&self) -> TabId {
        self.record.id
    }

    pub fn connection(&self) -> ConnectionId {
        self.record.connection
    }

    pub fn name(&self) -> CollectionName {
        self.record.name()
    }

    /// Known once the server listed the collection.
    fn kind(&self) -> Option<&CollectionKind> {
        self.collection.as_ref().map(|collection| &collection.kind)
    }

    pub fn is_view(&self) -> bool {
        matches!(self.kind(), Some(CollectionKind::View { .. }))
    }

    /// As `workspace.json` keeps it, at `place` among the tabs.
    pub fn record(&self, place: usize) -> DocumentsTab {
        let mut record = self.record.clone();
        record.place = place;
        record
    }

    /// The part in front. What the rest of the app asks of the tab is about that one.
    pub fn page(&self) -> DocumentsPage {
        self.record.page
    }

    pub fn set_page(&mut self, page: DocumentsPage, window: &mut Window, cx: &mut Context<Self>) {
        if self.record.page == page {
            return;
        }
        self.close_box(false, window, cx);
        self.record.page = page;
        cx.emit(Changed);
        cx.emit(PageShown);
        cx.notify();
    }

    fn part(&self, page: DocumentsPage) -> &Part {
        match page {
            DocumentsPage::Data => &self.data,
            DocumentsPage::Pipeline => &self.pipeline,
            DocumentsPage::Properties => &self.properties,
        }
    }

    fn part_mut(&mut self, page: DocumentsPage) -> &mut Part {
        match page {
            DocumentsPage::Data => &mut self.data,
            DocumentsPage::Pipeline => &mut self.pipeline,
            DocumentsPage::Properties => &mut self.properties,
        }
    }

    fn front(&self) -> &Part {
        self.part(self.record.page)
    }

    /// The first documents are on their way, or more of them or their count for longer than a
    /// moment.
    pub fn is_running(&self) -> bool {
        self.under_way(self.record.page).is_some()
    }

    /// As [`Self::is_running`], a count aside: Run ends one and reads.
    pub fn is_reading(&self) -> bool {
        let late = |work: &Work| work.since.elapsed() >= SPIN_AFTER;
        let part = self.front();
        let saving = self.saving.is_some() && self.record.page == DocumentsPage::Data;
        saving || part.work.is_some() || part.more.as_ref().is_some_and(late)
    }

    pub fn is_cancelling(&self) -> bool {
        self.under_way(self.record.page)
            .is_some_and(|work| work.cancelling)
    }

    /// What Cancel stops at a part: a read or a save, else a change of many documents, which has a
    /// connection of its own.
    fn under_way(&self, page: DocumentsPage) -> Option<&Work> {
        let bulk = self.bulk_work().filter(|_| page == DocumentsPage::Data);
        self.asked_now(page).or(bulk)
    }

    /// What the server is at for a part: a save, the first documents, else the older of more of them
    /// and their count, as it answers one request after another.
    fn asked_now(&self, page: DocumentsPage) -> Option<&Work> {
        if let Some(saving) = self.saving.as_ref().filter(|_| page == DocumentsPage::Data) {
            return Some(&saving.work);
        }
        let part = self.part(page);
        let counting = match page {
            DocumentsPage::Data => self.filter.counting.as_ref(),
            DocumentsPage::Pipeline | DocumentsPage::Properties => None,
        };
        let others = [part.more.as_ref(), counting].into_iter().flatten();
        let late = others.filter(|work| work.since.elapsed() >= SPIN_AFTER);
        part.work
            .as_ref()
            .or_else(|| late.min_by_key(|work| work.since))
    }

    fn under_way_mut(&mut self, page: DocumentsPage) -> Option<&mut Work> {
        let (part, counting) = match page {
            DocumentsPage::Data => (&mut self.data, self.filter.counting.as_mut()),
            DocumentsPage::Pipeline => (&mut self.pipeline, None),
            DocumentsPage::Properties => (&mut self.properties, None),
        };
        let others = [part.more.as_mut(), counting].into_iter().flatten();
        let late = others.filter(|work| work.since.elapsed() >= SPIN_AFTER);
        match &mut part.work {
            Some(work) => Some(work),
            None => late.min_by_key(|work| work.since),
        }
    }

    pub fn is_deleted(&self) -> bool {
        self.deleted
    }

    pub fn is_woken(&self) -> bool {
        self.woken
    }

    pub fn wake(&mut self) {
        self.woken = true;
    }

    /// The part in front read nothing yet, and is not reading. A pipeline runs only when asked.
    pub fn is_blank(&self) -> bool {
        let part = self.front();
        let nothing = match self.record.page {
            DocumentsPage::Data => part.shown.is_none(),
            DocumentsPage::Pipeline => false,
            DocumentsPage::Properties => !self.details.is_read() && part.problem.is_none(),
        };
        nothing && part.work.is_none() && part.area == Area::NotLoaded
    }

    pub fn area(&self) -> Area {
        self.front().area
    }

    pub fn problem(&self) -> Option<&Problem> {
        self.front().problem.as_ref()
    }

    pub fn status(&self) -> Option<&RunStatus> {
        self.front().shown.as_ref().map(|shown| &shown.status)
    }

    pub fn session_view(&self) -> SessionView<'_> {
        let part = self.front();
        match &part.documents {
            Some(documents) => SessionView::Connected(documents.server()),
            None if part.work.is_some() => SessionView::Connecting,
            None => SessionView::NotConnected,
        }
    }

    /// A part holds a connection, whichever is in front.
    pub fn is_connected(&self) -> bool {
        PARTS
            .iter()
            .any(|page| self.part(*page).documents.is_some())
    }

    /// The server is older than those querydo is tested with.
    pub fn is_untested(&self) -> bool {
        let documents = self.front().documents.as_ref();
        documents.is_some_and(|documents| documents.untested().is_some())
    }

    /// The grid in front: of the documents, or of a part of Properties.
    pub fn shown_table(&self) -> Option<Table> {
        let table = match self.record.page {
            DocumentsPage::Properties => self.details.table(),
            _ => self.front().shown.as_ref().map(|shown| &shown.table),
        };
        table.cloned()
    }

    pub fn result_find(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ResultFind>> {
        if self.record.page == DocumentsPage::Properties {
            return self.details.result_find(window, cx);
        }
        let shown = self.part_mut(self.record.page).shown.as_mut();
        Some(shown?.find(window, cx))
    }

    pub fn shown_find(&self, cx: &App) -> Option<Entity<ResultFind>> {
        let find = match self.record.page {
            DocumentsPage::Properties => self.details.find(),
            _ => self.front().shown.as_ref()?.find.clone(),
        };
        find.filter(|find| find.read(cx).is_open())
    }

    /// The least the documents take under the editor of Pipeline: the heads, two rows, the line
    /// under them, one that says something of them, and Find while it is open.
    pub fn page_min(&self, cx: &App) -> Pixels {
        let find = self.shown_find(cx);
        let find = find.map_or(px(0.), |find| find.read(cx).height());
        px(result_view::GRID_MIN + result_view::MESSAGE) + find
    }

    pub fn copy_text(&self, headers: bool, menu: bool, cx: &App) -> Option<(String, Pick)> {
        let table = self.shown_table()?;
        let table = table.read(cx);
        let pick = ResultGrid::pick(table, menu)?;
        Some((table.delegate().copy_text(&pick, headers), pick))
    }

    pub fn pin_column(&mut self, col: usize, pinned: bool, cx: &mut Context<Self>) {
        let part = self.part_mut(self.record.page);
        let Some(shown) = &part.shown else {
            return;
        };
        part.pins = shown.table.update(cx, |table, cx| {
            ResultGrid::pin_column(table, col, pinned, cx);
            table.delegate().pin_names()
        });
    }

    /// Load, Run and `⌘↵` at Data: the documents from the first one again. The connection stays open
    /// between reads, and one that dropped is opened again.
    pub fn run(&mut self, saved: &SavedConnection, window: &mut Window, cx: &mut Context<Self>) {
        if self.data.work.is_some() || self.saving.is_some() || self.is_over() {
            return;
        }
        self.woken = true;
        self.set_database(saved.config.kind, cx);
        let Some(sent) = self.read_filter(cx) else {
            return;
        };
        self.bulk_was_read();
        // The next read would wait for its answer.
        if self.is_counting() {
            self.give_way(cx);
        }
        self.start(DocumentsPage::Data, sent, saved, window, cx);
    }

    fn start(
        &mut self,
        page: DocumentsPage,
        sent: Sent,
        saved: &SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (name, memory) = (self.name(), self.memory.clone());
        let kept = self.kept_in_history(&sent, saved, cx);
        let query = DocumentQuery {
            read: sent.read(),
            limit: None,
        };
        let part = self.part_mut(page);
        part.problem = None;
        part.sent = Some(sent);
        let ending = part.ending.take();
        let opening = part
            .documents
            .clone()
            .ok_or_else(|| connect::open_documents(saved, memory, cx));
        let task = cx.spawn_in(window, async move |this, cx| {
            if let Some(ending) = ending {
                let _ = ending.await;
            }
            let read = read_first(&this, page, opening, (name, query), kept, cx).await;
            let _ = this.update_in(cx, |this, window, cx| match read {
                Ok((first, indexes)) => this.arrived(page, first, indexes, window, cx),
                Err(stop) => this.stopped(page, stop, cx),
            });
        });
        self.part_mut(page).work = Some(Work::new(saved.name.clone(), task, cx));
        cx.notify();
    }

    /// `⌘.`: the connection closes under the request, and the server stops it when it sees that.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.is_running() {
            return self.cancel_export(cx);
        }
        let page = self.record.page;
        if page == DocumentsPage::Data {
            self.cancel_bulk(cx);
            if self.cancel_save(cx) || self.asked_now(page).is_none() {
                return;
            }
        }
        let Some(documents) = self.front().documents.clone() else {
            return self.stopped(page, Stop::Read(Error::Cancelled), cx);
        };
        if let Some(work) = self.under_way_mut(page) {
            work.cancelling = true;
            drop(
                cx.global::<EngineBridge>()
                    .spawn(async move { documents.cancel().await }),
            );
            cx.notify();
        }
    }

    /// The filter or the sort is another one now. A tab that waits for Load goes on waiting.
    fn read_again(&mut self, cx: &mut Context<Self>) {
        if self.woken {
            // The window asks about edits first, and the answer may leave all as it is.
            if !self.has_edits(cx) {
                self.give_way(cx);
            }
            cx.emit(ReadAgain);
        }
        cx.notify();
    }

    /// What the server is at ends, as the filter it is about is no longer the one asked for.
    fn give_way(&mut self, cx: &mut Context<Self>) {
        let slow = self.asked_now(DocumentsPage::Data).is_some();
        let busy = self.data.work.take().is_some() || self.is_counting() || slow;
        self.filter.counting = None;
        let data = &mut self.data;
        if let Some(documents) = data.documents.clone().filter(|_| busy) {
            data.more = None;
            let ending = async move {
                let _ = documents.cancel().await;
            };
            data.ending = Some(cx.global::<EngineBridge>().spawn(ending));
        }
        cx.notify();
    }

    fn arrived(
        &mut self,
        page: DocumentsPage,
        (run, status): (Run, RunStatus),
        indexes: Vec<DocumentIndex>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if status.loaded == 0 {
            match &status.state {
                RunState::Failed(error) => {
                    return self.stopped(page, Stop::Read(error.clone()), cx);
                }
                RunState::Cancelled => {
                    return self.stopped(page, Stop::Read(Error::Cancelled), cx);
                }
                _ => {}
            }
        }
        let part = self.part_mut(page);
        let work = part.work.take();
        let since = work.as_ref().map(|work| work.since.elapsed());
        if let Some(work) = &work {
            part.server.clone_from(&work.name);
        }
        if let Some(asked) = work.and_then(|work| work.asked) {
            let came = match &status.state {
                RunState::Failed(error) => Err(error),
                _ => Ok(status.loaded),
            };
            asked.answered(came, Some(status.elapsed));
        }
        part.area = Area::NotLoaded;
        part.more = None;
        part.indexes = indexes;
        let sent = part.sent.take().unwrap_or_default();
        self.is_there(cx);
        let buffer = run.buffer();
        if page == DocumentsPage::Data {
            self.about = None;
            self._asking = None;
            self.filter.count = None;
            self.unsettled = None;
        }
        if sent.ran.as_ref().is_none_or(|ran| ran.keeps) {
            let keys = buffer.document_keys(&self.part(page).indexes);
            self.filter.keep_keys(keys);
        }
        let viewed = self.with_added(page, &sent, buffer);
        let mut grid = ResultGrid::new(viewed.clone(), Some(run.clone()));
        grid.served = Some(self.served(page, &sent, viewed.document_columns(), cx));
        grid.widen_for_marks();
        grid.edit.state = self.editability(page, &sent);
        grid.pin_named(&self.part(page).pins);
        let view = cx.entity().downgrade();
        grid.on_more = Some(Rc::new(move |cx| {
            let _ = view.update(cx, |view, cx| view.asked_more(page, cx));
        }));
        if let (Some(since), Some(outcome)) = (since, outcome(&status)) {
            cx.emit(Ended(RunEnd::Finished {
                time: time(since),
                outcome,
            }));
        }
        if let RunState::Failed(error) = &status.state {
            self.failed(page, error, cx);
        }
        let of_data = page == DocumentsPage::Data;
        let counts = of_data && status.state == RunState::Reading && sent.filter.is_none();
        let read = (run, status);
        let mut shown = Shown::new(read, grid, sent, Self::follow, window, cx);
        shown.view(viewed);
        // The column just clicked may be far to the right.
        if let Some(before) = self.data.shown.as_ref().filter(|_| of_data) {
            let across = |shown: &Shown| shown.table.read(cx).delegate().scroll.clone();
            let offset = point(across(before).offset().x, px(0.));
            across(&shown).set_offset(offset);
        }
        let opened = cx.subscribe_in(&shown.table, window, |this, table, event, window, cx| {
            this.cell_opened(table, event, window, cx)
        });
        let part = self.part_mut(page);
        part.shown = Some(shown);
        part._opened = Some(opened);
        if counts {
            self.ask_about(cx);
        }
        if page == DocumentsPage::Pipeline {
            self.dim(cx);
        }
        cx.notify();
    }

    /// The arrows, the funnels and the clicks of the heads of a read.
    fn served(
        &self,
        page: DocumentsPage,
        sent: &Sent,
        columns: &[DocumentColumn],
        cx: &Context<Self>,
    ) -> Served {
        if page == DocumentsPage::Pipeline {
            return self.piped(sent, columns);
        }
        let unnamed = self.unnamed(columns);
        let off = |why: SharedString| unnamed.iter().map(|at| (*at, why.clone())).collect();
        let view = cx.entity().downgrade();
        Served {
            arrows: sort::arrows(&sent.order, columns),
            empty: match sent.filter {
                Some(_) => t!("document_filter.no_match").into(),
                None => t!("documents.none").into(),
            },
            // The grid asks from inside its own update, and the answer reads the grid.
            ask: Rc::new(move |asked, _, cx| {
                let view = view.clone();
                cx.defer(move |cx| {
                    let _ = view.update(cx, |view, cx| view.head_asked(asked, cx));
                });
            }),
            unfilterable: off(t!("document_filter.no_key").into()),
            filtered: self.filtered(&sent.text, columns),
            unsortable: off(t!("documents.no_sort").into()),
            added: self.added(page, columns),
            links: self.linked(page, sent, columns),
            score: None,
            no_similar: None,
        }
    }

    /// Only of a collection: for a view the server would count one document after another.
    fn ask_about(&mut self, cx: &mut Context<Self>) {
        let Some(documents) = self
            .data
            .documents
            .clone()
            .filter(|_| self.kind() == Some(&CollectionKind::Collection))
        else {
            return;
        };
        let name = self.name();
        let asking = cx
            .global::<EngineBridge>()
            .spawn(async move { documents.about(&name).await });
        self._asking = Some(cx.spawn(async move |this, cx| {
            let about = asking.await.ok().and_then(Result::ok);
            let _ = this.update(cx, |this, cx| {
                this.about = about;
                cx.notify();
            });
        }));
    }

    /// The grid neared its end, and asks again at each frame until the documents are there.
    fn asked_more(&mut self, page: DocumentsPage, cx: &mut Context<Self>) {
        let part = self.part_mut(page);
        let shown = part.shown.as_ref();
        let reading = shown.is_some_and(|shown| shown.status.state == RunState::Reading);
        if part.more.is_none() && reading {
            part.more = Some(Work::new(String::new(), Task::ready(()), cx));
        }
    }

    /// More documents of the read shown, or its end.
    fn follow(&mut self, table: EntityId, status: RunStatus, cx: &mut Context<Self>) {
        let of = |shown: &Shown| shown.table.entity_id() == table && shown.status != status;
        let page = PARTS
            .into_iter()
            .find(|page| self.part(*page).shown.as_ref().is_some_and(of));
        let Some(page) = page else {
            return;
        };
        let outlives = self.outlives();
        let part = self.part_mut(page);
        if let Some(shown) = &mut part.shown {
            shown.came(status.clone(), cx);
        }
        let more = part.more.take();
        match &status.state {
            // It ended with the collection, which the line over the documents says.
            _ if outlives => {}
            RunState::Failed(error) => {
                let is_gone = matches!(error, Error::NoSuchCollection(_));
                let server = part.server.clone();
                if !is_gone || !self.outlive(self.not_found(&server), cx) {
                    self.failed(page, error, cx);
                }
            }
            // Given up for the read under way.
            RunState::Cancelled if part.work.is_some() => {}
            RunState::Cancelled => {
                let after = more.map_or(status.elapsed, |more| more.since.elapsed());
                part.problem = Some(Problem::Cancelled(after));
            }
            _ => {}
        }
        cx.notify();
    }

    fn stopped(&mut self, page: DocumentsPage, stop: Stop, cx: &mut Context<Self>) {
        let of_properties = page == DocumentsPage::Properties;
        let known = of_properties && self.details.is_read();
        let part = self.part_mut(page);
        let Some(mut work) = part.work.take() else {
            return;
        };
        if let (Some(asked), Stop::Read(error)) = (work.asked.take(), &stop) {
            asked.answered(Err(error), None);
        }
        let after = work.since.elapsed();
        let sent = part.sent.take().unwrap_or_default();
        let mut refused = None;
        part.area = Area::NotLoaded;
        match stop {
            Stop::Read(Error::Cancelled) if known => {}
            Stop::Read(Error::Cancelled) if part.shown.is_some() => {
                part.problem = Some(Problem::Cancelled(after));
            }
            Stop::Read(Error::Cancelled) => part.area = Area::Cancelled(after),
            Stop::Read(Error::NoSuchCollection(_)) => {
                part.area = Area::Gone;
                let had = part.shown.is_some();
                self.record.gone = true;
                cx.emit(Changed);
                let said = self.not_found(&work.name);
                if self.outlive(said.clone(), cx) {
                    refused = Some(said);
                } else if known || had {
                    let gone = gone_text(&self.record.collection, &work.name);
                    let text = format!("{gone} {}", t!("collection.gone_note"));
                    self.part_mut(page).problem = Some(Problem::Failed(text.into()));
                }
                // It may come back as something else.
                self.collection = None;
            }
            Stop::Read(error) => {
                refused = match page {
                    DocumentsPage::Data => self.filter_refused(&error, &sent, cx),
                    DocumentsPage::Pipeline => self.pipeline_refused(&error, cx),
                    DocumentsPage::Properties => None,
                };
                if refused.is_none() {
                    self.failed(page, &error, cx);
                }
            }
            Stop::NotConnected(failure) => {
                let text = t!("connection.not_connected", reason = failure.reason);
                part.problem = Some(Problem::Failed(text.into()));
            }
        }
        if page == DocumentsPage::Pipeline {
            self.dim(cx);
        }
        let reason = match &self.part(page).problem {
            Some(Problem::Failed(reason)) => Some(reason.clone()),
            _ => refused,
        };
        if let Some(reason) = reason.filter(|_| !work.cancelling) {
            cx.emit(Ended(RunEnd::Failed(reason.to_string())));
        }
        cx.notify();
    }

    fn failed(&mut self, page: DocumentsPage, error: &Error, cx: &mut Context<Self>) {
        let problem = match error {
            Error::ResultDropped => Problem::Dropped,
            error if page == DocumentsPage::Properties => {
                Problem::Failed(self.not_read(&failure_text(error)))
            }
            error => Problem::Failed(failure_text(error)),
        };
        let part = self.part_mut(page);
        part.problem = Some(problem);
        if connect::is_lost(error) {
            connect::close_readers(part.documents.take(), cx);
            if page == DocumentsPage::Properties {
                self.indexes.lose_sight();
            }
        }
    }

    /// Disconnect, or the connection was edited: what was read stays, and the next Run opens a new
    /// connection.
    pub fn drop_documents(&mut self, cx: &mut Context<Self>) {
        for page in PARTS {
            if self.part(page).work.is_some() {
                self.stopped(page, Stop::Read(Error::Cancelled), cx);
            }
            let part = self.part_mut(page);
            part.more = None;
            connect::close_readers(part.documents.take(), cx);
        }
        self.filter.counting = None;
        self._asking = None;
        self.indexes.lose_sight();
        cx.notify();
    }

    pub fn connection_deleted(&mut self, cx: &mut Context<Self>) {
        self.deleted = true;
        self.drop_documents(cx);
    }

    /// On quit, for the window to close them with the sessions.
    pub fn take_documents(&mut self) -> Vec<DocumentsHandle> {
        self.stop_export();
        self.saving = None;
        self.filter.counting = None;
        let taken = PARTS.into_iter().filter_map(|page| {
            let part = self.part_mut(page);
            part.work = None;
            part.more = None;
            part.documents.take()
        });
        taken.collect()
    }
}

/// Connects when needed, reads the indexes, whose keys have a column seen or not, then the first
/// documents.
async fn read_first(
    this: &WeakEntity<DocumentsView>,
    page: DocumentsPage,
    opening: Result<DocumentsHandle, Opening<DocumentsHandle>>,
    (name, query): (CollectionName, DocumentQuery),
    kept: Option<(Recorder, DocumentsRead)>,
    cx: &mut AsyncWindowContext,
) -> Result<((Run, RunStatus), Vec<DocumentIndex>), Stop> {
    let documents = opened(this, page, opening, cx).await?;
    let (from, of) = (documents.clone(), name.clone());
    let indexes = asked(this, page, cx, async move { from.indexes(&of).await }).await;
    let mut indexes = optional(indexes)?.unwrap_or_default();
    let known = this
        .update(cx, |this, _| this.collection.is_some())
        .unwrap_or_default();
    // The server answers with no index also for a name it does not know, and an empty collection
    // is what reading that would look like.
    if (!known || indexes.is_empty()) && is_listed(&name) {
        optional(listed(this, page, &documents, &name, cx).await)?;
    }
    match &query.read {
        DocumentRead::Find { .. } => {
            sort::ask_how(this, &documents, &name, &query, &indexes, cx).await?
        }
        DocumentRead::Pipeline(_) => {
            // An index of the collection says nothing of documents a stage made.
            let kept = this.update(cx, |this, _| this.keeps_documents());
            if !kept.unwrap_or_default() {
                indexes.clear();
            }
        }
    }
    goes_on(this, page, cx)?;
    let shown = this.update(cx, |this, _| {
        let part = this.part_mut(page);
        if let Some(work) = &mut part.work {
            work.asked = kept.map(|(recorder, read)| recorder.documents(&read));
        }
        let shown = part.shown.as_ref();
        shown.map(|shown| shown.run.buffer().clone())
    });
    let shown = shown.ok().flatten();
    let run = documents.read_instead(&name, query, indexes.clone(), shown.as_ref());
    Ok((first_rows(run, false).await?, indexes))
}

/// The connection of a part, opened now when it has none.
async fn opened(
    this: &WeakEntity<DocumentsView>,
    page: DocumentsPage,
    opening: Result<DocumentsHandle, Opening<DocumentsHandle>>,
    cx: &mut AsyncWindowContext,
) -> Result<DocumentsHandle, Stop> {
    let opening = match opening {
        Ok(documents) => return Ok(documents),
        Err(opening) => opening,
    };
    let (documents, _) = opening.await.map_err(Stop::NotConnected)?;
    this.update(cx, |this, cx| {
        this.part_mut(page).documents = Some(documents.clone());
        cx.notify();
    })
    .map_err(|_| Stop::Read(Error::Cancelled))?;
    Ok(documents)
}

/// The collection as the server lists it, and [`Error::NoSuchCollection`] when it does not.
async fn listed(
    this: &WeakEntity<DocumentsView>,
    page: DocumentsPage,
    documents: &DocumentsHandle,
    name: &CollectionName,
    cx: &mut AsyncWindowContext,
) -> Result<DocumentCollection, Stop> {
    let (from, database) = (documents.clone(), name.database.clone());
    let all = asked(
        this,
        page,
        cx,
        async move { from.collections(&database).await },
    )
    .await?;
    let found = all.into_iter().find(|known| known.name == name.collection);
    let found =
        found.ok_or_else(|| Stop::Read(Error::NoSuchCollection(name.collection.clone())))?;
    let _ = this.update(cx, |this, _| this.collection = Some(found.clone()));
    Ok(found)
}

/// The answer to a question the documents can be read without: a user may read a collection and not
/// see its indexes. A cancel and a lost connection still stop the read.
fn optional<T>(answer: Result<T, Stop>) -> Result<Option<T>, Stop> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(Stop::Read(error)) if is_answer(&error) => Ok(None),
        Err(stop) => Err(stop),
    }
}

/// The server lists every collection but those it keeps for itself.
pub(crate) fn is_listed(name: &CollectionName) -> bool {
    !name.collection.starts_with(OF_THE_SERVER)
}

/// A no from the server to one question, after which it answers the next.
pub(crate) fn is_answer(error: &Error) -> bool {
    !matches!(error, Error::Cancelled | Error::NoSuchCollection(_)) && !connect::is_lost(error)
}

/// A question to the server, not sent once Cancel was pressed.
async fn asked<T: Send + 'static>(
    this: &WeakEntity<DocumentsView>,
    page: DocumentsPage,
    cx: &mut AsyncWindowContext,
    question: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> Result<T, Stop> {
    goes_on(this, page, cx)?;
    let asking = this
        .update(cx, |_, cx| cx.global::<EngineBridge>().spawn(question))
        .map_err(|_| Stop::Read(Error::Cancelled))?;
    asking
        .await
        .unwrap_or_else(|_| {
            Err(Error::ConnectionLost {
                message: t!("connection.engine_stopped").into_owned(),
            })
        })
        .map_err(Stop::Read)
}

fn goes_on(
    this: &WeakEntity<DocumentsView>,
    page: DocumentsPage,
    cx: &mut AsyncWindowContext,
) -> Result<(), Stop> {
    let goes_on = this.update(cx, |this, _| {
        let work = this.part(page).work.as_ref();
        work.is_some_and(|work| !work.cancelling)
    });
    match goes_on {
        Ok(true) => Ok(()),
        _ => Err(Stop::Read(Error::Cancelled)),
    }
}

/// What a read gave, for a toast.
fn outcome(status: &RunStatus) -> Option<String> {
    let documents = count(status.loaded);
    Some(match status.state {
        RunState::Done => documents_text(status.loaded),
        RunState::Reading => t!("documents.loaded", documents = documents).into(),
        RunState::CapReached(_) => t!("documents.capped", documents = documents).into(),
        _ => return None,
    })
}

fn documents_text(documents: usize) -> String {
    match documents {
        1 => t!("documents.one").into(),
        _ => t!("documents.count", documents = count(documents)).into(),
    }
}

/// How many documents there are of those the grid loads.
#[derive(Clone, Copy, Debug)]
enum Total {
    /// The number the server keeps for the whole collection.
    About(u64),
    /// Those the filter keeps, counted one by one.
    Counted(u64),
}

/// The line under the documents: how many of how many, and their state, then the time. `total` is
/// left out once more documents came than the server had counted.
fn footer_text(
    status: &RunStatus,
    loaded: usize,
    total: Option<Total>,
) -> (String, Option<String>) {
    let documents = count(loaded);
    let elapsed = Some(time(status.elapsed));
    let total = total.and_then(|total| {
        let (Total::About(number) | Total::Counted(number)) = total;
        let number = usize::try_from(number).ok()?;
        (number >= loaded).then(|| (total, count(number)))
    });
    match &status.state {
        RunState::Reading => {
            let text = match total {
                Some((Total::About(_), about)) => t!(
                    "documents.loaded_of_more",
                    documents = documents,
                    about = about
                ),
                Some((Total::Counted(_), all)) => {
                    t!(
                        "documents.loaded_of_counted",
                        documents = documents,
                        all = all
                    )
                }
                None => t!("documents.loaded_more", documents = documents),
            };
            (text.into(), elapsed)
        }
        RunState::Cancelled => (
            t!("documents.cancelled", documents = documents).into(),
            None,
        ),
        RunState::CapReached(_) => {
            let text = match total {
                Some((Total::Counted(_), all)) => {
                    t!("documents.capped_of", documents = documents, all = all)
                }
                _ => t!("documents.capped", documents = documents),
            };
            (text.into(), elapsed)
        }
        RunState::Closed(_) => (t!("documents.closed", documents = documents).into(), None),
        RunState::Failed(_) => (t!("documents.loaded", documents = documents).into(), None),
        _ => (documents_text(loaded), elapsed),
    }
}

/// The documents stopped at a memory cap: which one, as a Result tab says it, and what helps, in
/// the words of `hint`. `shared`: both parts hold documents, which count toward the cap of the tab.
fn capped_text(status: &RunStatus, shared: bool, hint: Option<&str>) -> Option<SharedString> {
    let documents = count(status.loaded);
    let text = match status.state {
        RunState::CapReached(MemoryCap::Session) => {
            t!("documents.cap_session", documents = documents)
        }
        RunState::CapReached(MemoryCap::App) => t!("documents.cap_app", documents = documents),
        _ => return None,
    };
    let mut said = vec![text];
    if shared && status.state == RunState::CapReached(MemoryCap::Session) {
        said.push(t!("documents.cap_shared"));
    }
    said.extend(hint.map(Into::into));
    Some(said.join(" ").into())
}

/// Data, Pipeline and Properties, the read under way while what the last one gave shows, and Value
/// Panel; at Properties, when it was read and Read Again.
pub fn strip(
    view: &Entity<DocumentsView>,
    panel_open: bool,
    cx: &mut Context<MainWindow>,
) -> impl IntoElement + use<> {
    let tokens = tokens(cx);
    let read = view.read(cx);
    let page = read.record.page;
    let progress = read
        .asked_now(page)
        .filter(|work| match page {
            DocumentsPage::Properties => {
                read.details.is_read() && work.since.elapsed() >= SPIN_AFTER
            }
            _ => read.front().shown.is_some(),
        })
        .map(|work| progress(work, cx));
    h_flex()
        .id("collection-strip")
        .test_support()
        .flex_none()
        .h(px(STRIP))
        .pl(px(4.))
        .pr(px(8.))
        .gap(px(8.))
        .bg(color(tokens.panel))
        .border_b_1()
        .border_color(color(tokens.line))
        .children(PARTS.map(|part| page_tab(view, part, page, cx)))
        .child(div().flex_1())
        .children(progress)
        .children(match page {
            DocumentsPage::Properties => properties::tools(view.read(cx), cx),
            _ => Some(result_view::value_panel_button(panel_open, cx).into_any_element()),
        })
}

fn page_tab(
    view: &Entity<DocumentsView>,
    page: DocumentsPage,
    shown: DocumentsPage,
    cx: &App,
) -> impl IntoElement + use<> {
    let (id, label): (_, SharedString) = match page {
        DocumentsPage::Data => ("page-data", t!("properties.data").into()),
        DocumentsPage::Pipeline => ("page-pipeline", t!("pipeline.pipeline").into()),
        DocumentsPage::Properties => ("page-properties", t!("properties.properties").into()),
    };
    let on = page == shown;
    let view = view.clone();
    ui::tabs::tab(id, on, STRIP, cx)
        .test_support()
        .aria_label(label.clone())
        .aria_selected(on)
        .cursor_pointer()
        .child(label)
        .on_click(move |_, window, cx| {
            view.update(cx, |view, cx| view.set_page(page, window, cx));
        })
}

/// What Data and Pipeline show; [`properties_page`] is the third part. `name`: the connection of
/// the tab, unless that was deleted. `narrow`: there is no room for long lines.
pub fn page(
    view: &Entity<DocumentsView>,
    name: Option<&str>,
    focus: &FocusHandle,
    menu: Option<GridMenu>,
    panel: Option<Panel>,
    narrow: bool,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let read = view.read(cx);
    let (part, of_data) = (read.front(), read.record.page == DocumentsPage::Data);
    let mut messages = Vec::new();
    if of_data {
        messages.extend(bulk::lines(read, cx));
    }
    let shown = part.shown.as_ref();
    messages.extend(shown.and_then(|shown| gone::line(read, Some(shown), cx)));
    if let Some(shown) = part.shown.as_ref().filter(|_| of_data) {
        messages.extend(result_view::edit_lines(shown.table.read(cx).delegate(), cx));
    }
    messages.extend(part.problem.as_ref().map(|problem| line(read, problem, cx)));
    let capped = part.shown.as_ref().and_then(|shown| {
        let shared = read.data.shown.is_some() && read.pipeline.shown.is_some();
        let hint = match of_data {
            true if shown.sent.filter.is_some() => None,
            true => Some(t!("documents.cap_filter")),
            false => Some(t!("pipeline.cap_stage")),
        };
        capped_text(&shown.status, shared, hint.as_deref())
    });
    messages.extend(capped.map(|text| capped_line(text, cx)));
    let ran = part
        .shown
        .as_ref()
        .and_then(|shown| shown.sent.ran.as_ref());
    messages.extend(ran.and_then(|ran| pipeline::after_line(ran, narrow, cx)));
    let no_match = read.no_match(cx).filter(|_| of_data);
    let unindexed = read.unindexed().filter(|_| of_data);
    let sorted = unindexed.filter(|_| part.shown.is_some());
    let note = sorted.map(|unindexed| sort::unindexed_line(unindexed, view, cx));
    let message = lines(messages, cx);
    let find = read.shown_find(cx);
    let (body, panel, footer) = match (&part.shown, &part.work) {
        (Some(shown), _) if no_match.is_some() => {
            let mistaken = no_match.flatten();
            let wrong_link = match mistaken {
                None => links::not_there(read, name, cx),
                Some(_) => None,
            };
            let page = wrong_link.unwrap_or_else(|| filter::no_match(mistaken.as_ref(), cx));
            (page, None, Some(footer(read, shown, cx)))
        }
        (Some(shown), _) => (
            result_view::grid(
                GridOf::Documents(view),
                &shown.table,
                menu,
                read.can_export(cx),
                cx,
            ),
            panel,
            Some(footer(read, shown, cx)),
        ),
        (None, Some(work)) => {
            let note = match unindexed {
                Some(unindexed) => unindexed.waiting(),
                None => t!("documents.waiting").into(),
            };
            (waiting(work, work.text(), Some(note), cx), None, None)
        }
        (None, None) if !of_data && part.area == Area::NotLoaded && name.is_some() => {
            (pipeline::not_run(cx), None, None)
        }
        (None, None) => {
            let cancelled = t!("documents.cancelled_note").into();
            let collection = &read.record.collection;
            let wrong_link = links::not_there(read, name, cx).filter(|_| of_data);
            let area = wrong_link
                .unwrap_or_else(|| reading::area(part.area, collection, name, cancelled, cx));
            (area, None, None)
        }
    };
    let base = v_flex()
        .id("documents-page")
        .track_focus(focus)
        .flex_1()
        .min_h_0()
        .test_support();
    Page {
        find,
        message,
        strip: None,
        body,
        panel,
        note,
        footer,
    }
    .fill(base, cx)
    .into_any_element()
}

fn line(view: &DocumentsView, problem: &Problem, cx: &Context<MainWindow>) -> AnyElement {
    match problem {
        Problem::Failed(text) => problem_line(text.clone(), cx),
        Problem::Cancelled(after) => {
            let text = t!("documents.cancelled_shown", time = time(*after));
            message::plain("documents-cancelled", Tone::Info, text.into(), cx)
        }
        Problem::Dropped => {
            let loaded = view.status().map_or(0, |status| status.loaded);
            let text = t!("documents.dropped", documents = count(loaded));
            let again = small_button(
                "documents-run-again",
                None,
                t!("result.run_again").into(),
                cx,
            )
            .on_click(cx.listener(|this, _, window, cx| this.read_documents_again(window, cx)));
            message::with_fix(
                "documents-dropped",
                Tone::Warn,
                None,
                text.into(),
                None,
                Some(again.into_any_element()),
                cx,
            )
        }
    }
}

fn footer(view: &DocumentsView, shown: &Shown, cx: &Context<MainWindow>) -> Footer {
    let exporting = view.exporting();
    if let Some(exporting) = exporting.filter(|_| view.export_in_view()) {
        return Footer::line(result_view::export_footer(exporting, cx));
    }
    let grid = shown.table.read(cx).delegate();
    if grid.block().is_some() {
        return Footer::picked(result_view::block_bar(grid, cx));
    }
    let picked = grid.selected_rows().len();
    if picked > 1 {
        let rows = view.takes_edits().then(|| shown.table.read(cx));
        return Footer::picked(result_view::selection_bar(
            rows,
            Some(view.can_export(cx)),
            picked,
            cx,
        ));
    }
    let of_data = view.record.page == DocumentsPage::Data;
    let counted = view.filter.count.map(Total::Counted);
    let total = counted.or(view.about.map(Total::About));
    let total = total.filter(|_| of_data);
    // Those a save added count, and those it deleted do not.
    let (added, gone) = grid.edit.saved_rows();
    let there = (shown.status.loaded + added).saturating_sub(gone);
    let (documents, elapsed) = match grid.is_cut() {
        _ if view.outlives() => (gone::documents(shown, cx), None),
        true => (bulk::cut_text(view, grid), Some(time(shown.status.elapsed))),
        false => footer_text(&shown.status, there, total),
    };
    let mut parts = vec![result_view::said("result-rows", documents.into())];
    if of_data && view.can_count() {
        let button = small_button(
            "documents-count",
            None,
            t!("documents.count_all").into(),
            cx,
        )
        .on_click(cx.listener(|this, _, window, cx| {
            this.with_documents(window, cx, |view, _, cx| view.count(cx))
        }));
        parts.push(ui::button::off(button, view.is_counting()).into_any_element());
    }
    parts.extend(elapsed.map(|elapsed| div().child(elapsed).into_any_element()));
    parts.push(div().flex_1().into_any_element());
    if let Some(cell) = result_view::selected_cell(&shown.table, cx) {
        parts.push(result_view::said("selected-cell", cell));
    }
    parts.push(result_view::export_button(
        view.can_export(cx),
        exporting,
        cx,
    ));
    match bulk::lock(view).filter(|_| of_data) {
        Some(lock) => parts.push(lock),
        None => parts.extend(result_view::edit_footer(grid, cx)),
    }
    Footer::line(parts)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use qd_core::Error;
    use qd_engine::{CloseReason, MemoryCap, RunState, RunStatus};

    use super::{Total, capped_text, footer_text};

    fn status(state: RunState, loaded: usize) -> RunStatus {
        RunStatus {
            state,
            outcome: None,
            loaded,
            elapsed: Duration::from_millis(4),
            warnings: Vec::new(),
            more_sets: false,
        }
    }

    #[test]
    fn the_line_says_how_many_of_how_many() {
        let said = |state: RunState, loaded, about: Option<u64>| {
            footer_text(&status(state, loaded), loaded, about.map(Total::About))
        };
        let reading = |loaded, about| said(RunState::Reading, loaded, about).0;
        assert_eq!(
            reading(200, Some(1_000_000)),
            "200 of about 1,000,000 documents loaded · scroll for more"
        );
        assert_eq!(reading(200, None), "200 documents loaded · scroll for more");
        // Documents added since the server counted.
        assert_eq!(
            reading(1_200, Some(900)),
            "1,200 documents loaded · scroll for more"
        );
        assert_eq!(said(RunState::Done, 0, None).0, "0 documents");
        assert_eq!(said(RunState::Done, 1, Some(5)).0, "1 document");
        assert_eq!(
            said(RunState::Done, 1_200, None),
            ("1,200 documents".into(), Some("4 ms".into()))
        );
        assert_eq!(
            said(RunState::Cancelled, 1_200, Some(5_000)),
            ("1,200 documents · cancelled".into(), None)
        );
        assert_eq!(
            said(RunState::Closed(CloseReason::ByUser), 200, None).0,
            "200 documents · closed"
        );
        assert_eq!(
            said(RunState::Failed(Error::ResultDropped), 1_200, None).0,
            "1,200 documents loaded"
        );
    }

    #[test]
    fn a_count_is_exact_until_more_documents_come() {
        let said = |state: RunState, loaded| {
            footer_text(&status(state, loaded), loaded, Some(Total::Counted(51_455))).0
        };
        assert_eq!(
            said(RunState::Reading, 200),
            "200 of 51,455 documents loaded · scroll for more"
        );
        assert_eq!(
            said(RunState::Reading, 51_600),
            "51,600 documents loaded · scroll for more"
        );
        assert_eq!(
            said(RunState::CapReached(MemoryCap::Session), 40_000),
            "40,000 of 51,455 documents · memory limit reached"
        );
        assert_eq!(said(RunState::Done, 51_455), "51,455 documents");
    }

    #[test]
    fn a_full_tab_says_which_limit_stopped_it() {
        let full = |cap| status(RunState::CapReached(cap), 710_000);
        let tab = "Stopped at this tab's 256 MB memory limit, with 710,000 documents loaded.";
        let said = |shared, hint| capped_text(&full(MemoryCap::Session), shared, hint).unwrap();
        assert_eq!(said(false, None), tab);
        assert_eq!(
            said(false, Some("Add a filter.")),
            format!("{tab} Add a filter.")
        );
        assert_eq!(
            said(true, Some("Add a filter.")),
            format!("{tab} Data and Pipeline share this limit. Add a filter.")
        );
        let app = capped_text(&full(MemoryCap::App), true, None).unwrap();
        assert!(app.starts_with("Stopped at querydo's 1 GB memory limit"));
        assert!(!app.contains("share this limit"));
        assert_eq!(capped_text(&status(RunState::Done, 1), true, None), None);
    }
}
