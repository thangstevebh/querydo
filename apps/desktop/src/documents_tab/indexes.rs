//! Creating and dropping an index of the collection: why neither can be done now, those that the
//! server is building, and what became of each. All of it goes over connections of its own, so the
//! tab goes on reading meanwhile. The server builds an index with nobody there: Disconnect, closing
//! the tab and quitting leave it at work.

use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::*;
use qd_core::{
    CollectionKind, DocumentBytes, DocumentCollection, DocumentIndex, Error, IndexBuilding,
    NewDocumentIndex, Value,
};
use qd_engine::{
    AfterLoss, AskedDrop, AskedIndex, DocumentTexts, DocumentsHandle, DropError, DropPlan,
    IndexDropped, IndexEnd, IndexPlan, IndexRun, IndexStop,
};
use qd_store::{DocumentsPage, SavedConnection};
use rust_i18n::t;

use super::bulk::on_runtime;
use super::filter::{known_keys, text_problem};
use super::properties::{keys_text, text};
use super::{DocumentsView, OF_THE_SERVER};
use crate::bridge::{EngineBridge, heard};
use crate::connect;
use crate::grid::{RowWork, Stop};
use crate::history::{Recorder, Target};
use crate::result::{Icon as MessageIcon, count, long_time, span, time};
use crate::result_view::{message_row, small_button};
use crate::suggest::{DocumentKeysNow, DocumentPart, NamesNow};
use crate::table_parts::{size, yes};
use crate::ui::{self, Tone};
use crate::window::MainWindow;

/// The index that every collection has, and that the server never drops.
const OF_IDS: &str = "_id_";
/// The column of Properties from which on a row says how far its index is.
const OPTIONS: usize = 3;
/// How often the time and the percentage of an index being built are drawn again.
const DRAW_EVERY: Duration = Duration::from_millis(500);
/// How often the server is asked about the ones that no run of this tab follows.
const ASK_EVERY: Duration = Duration::from_secs(2);

/// What became of an index, for a window that does not show it.
pub struct IndexEnded(pub Tone, pub SharedString);

impl EventEmitter<IndexEnded> for DocumentsView {}

/// The indexes were read.
pub struct IndexesRead;

impl EventEmitter<IndexesRead> for DocumentsView {}

/// An index that the user read the command of, and the connection it was looked at over.
#[derive(Clone)]
pub struct ReviewedIndex {
    pub plan: Arc<IndexPlan>,
    pub index: NewDocumentIndex,
    documents: DocumentsHandle,
}

/// The same of a drop.
#[derive(Clone)]
pub struct ReviewedDrop {
    pub plan: Arc<DropPlan>,
    documents: DocumentsHandle,
}

/// What the tab knows of an index, for the question before it is dropped.
#[derive(Default)]
pub struct IndexFacts {
    pub size: Option<String>,
    /// About how many documents the collection has.
    pub documents: Option<u64>,
    /// The other indexes of the collection.
    pub others: Vec<DocumentIndex>,
}

#[derive(Default)]
pub(super) struct Indexes {
    /// The number of the last run or line, so that each has one of its own.
    last: usize,
    runs: Vec<Making>,
    found: Vec<Found>,
    dropping: Vec<Dropping>,
    told: Vec<Told>,
    /// Properties is to be read once more after the read under way.
    again: bool,
    /// The connection that Properties was read over.
    read_over: Option<ReadOver>,
    follows: bool,
    _following: Option<Task<()>>,
}

struct ReadOver {
    target: Target,
    read_only: bool,
}

/// An index that the user asked for here.
struct Making {
    id: usize,
    index: NewDocumentIndex,
    name: String,
    run: IndexRun,
    _end: Task<()>,
}

/// One that the server was building when Properties was read, and nobody here follows.
struct Found {
    name: String,
    percent: Option<u8>,
    since: Instant,
    /// The connection it was seen over is gone.
    unseen: bool,
    stopping: Option<Task<()>>,
}

struct Dropping {
    id: usize,
    name: String,
    _end: Task<()>,
}

/// What became of an index, until the user is through with it.
struct Told {
    id: usize,
    tone: Tone,
    text: SharedString,
    offer: Option<Offer>,
    /// It has nothing more to say once something else is done to an index.
    passing: bool,
}

enum Offer {
    /// The filter that finds the documents with the same values.
    ShowThem(String),
    ReadAgain,
}

fn said(error: impl std::fmt::Display) -> SharedString {
    error.to_string().into()
}

impl Indexes {
    fn next(&mut self) -> usize {
        self.last += 1;
        self.last
    }

    fn is_at_work(&self) -> bool {
        let seen = self.found.iter().any(|found| !found.unseen);
        seen || !self.runs.is_empty() || !self.dropping.is_empty()
    }

    /// Another create or drop begins, or Read Again: what went well has nothing more to say.
    fn go_on(&mut self) {
        self.told.retain(|told| !told.passing);
    }

    /// Load and Read Again.
    pub fn read_over(&mut self, saved: &SavedConnection) {
        self.go_on();
        self.read_over = Some(ReadOver {
            target: Target::of(saved),
            read_only: saved.config.read_only,
        });
    }

    /// The name of that connection.
    pub fn server(&self) -> String {
        let over = self.read_over.as_ref();
        over.map_or_else(String::new, |over| over.target.name.clone())
    }

    /// The connection of Properties is gone.
    pub fn lose_sight(&mut self) {
        self.again = false;
        self.found.iter_mut().for_each(|found| found.unseen = true);
    }

    fn run_of(&self, name: &str) -> Option<&Making> {
        self.runs.iter().find(|making| making.name == name)
    }

    fn is_dropping(&self, name: &str) -> bool {
        self.dropping.iter().any(|dropping| dropping.name == name)
    }

    /// The server is building it.
    fn is_building(&self, name: &str) -> bool {
        self.run_of(name).is_some() || self.found.iter().any(|found| found.name == name)
    }

    /// What its row says in the place of its options.
    fn stands_for(&self, name: &str) -> Option<Value> {
        let said = match (self.is_dropping(name), self.is_building(name)) {
            (true, _) => t!("indexes.dropping"),
            (_, true) => t!("indexes.building"),
            _ => return None,
        };
        Some(text(&said))
    }
}

/// `Building · 21%`.
fn building(percent: Option<u8>) -> SharedString {
    match percent {
        Some(percent) => t!("indexes.building_at", percent = percent).into(),
        None => t!("indexes.building").into(),
    }
}

/// What stands in the way.
impl DocumentsView {
    /// Why no index of the collection can be created or dropped here; `None` when they can.
    pub fn indexes_off(&self, read_only: bool) -> Option<SharedString> {
        let name = &self.record.collection;
        if self.deleted {
            return Some(t!("table.no_connection").into());
        }
        if self.outlives() {
            return Some(t!("gone.nothing_to_change").into());
        }
        if read_only {
            return Some(t!("indexes.read_only").into());
        }
        match self.kind() {
            Some(CollectionKind::Collection) => None,
            Some(CollectionKind::View { .. }) => Some(t!("indexes.view", name = name).into()),
            Some(CollectionKind::TimeSeries) => Some(t!("indexes.time_series", name = name).into()),
            None if name.starts_with(OF_THE_SERVER) || self.details.is_read() => {
                Some(t!("documents.not_listed").into())
            }
            None => Some(t!("indexes.not_read").into()),
        }
    }

    /// The same of dropping this one.
    pub fn drop_index_off(&self, index: &str, read_only: bool) -> Option<SharedString> {
        if let Some(why) = self.indexes_off(read_only) {
            return Some(why);
        }
        if self.indexes.is_dropping(index) {
            return Some(t!("indexes.dropping_now").into());
        }
        let building = self.indexes.is_building(index);
        index_off(index).or_else(|| building.then(|| t!("indexes.building_now").into()))
    }

    /// The tree has read what the collection is, and the tab has not yet.
    pub fn know_collection(&mut self, collection: DocumentCollection) {
        if collection.name == self.record.collection {
            self.collection.get_or_insert(collection);
        }
    }

    /// The index of this name, as it was read.
    pub fn index_named(&self, name: &str) -> Option<&DocumentIndex> {
        let mut indexes = self.details.indexes().iter();
        indexes.find(|index| index.name == name)
    }

    /// The index whose row was right-clicked; its name is the cell picked then, as for `⌘C`.
    pub fn pick_right_clicked(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let grid = self.details.index_grid()?;
        let (row, _) = grid.table.read(cx).right_clicked_cell()?;
        let name = match grid.rows().get(row)?.first()? {
            Value::Text(name) => name.to_string(),
            _ => return None,
        };
        grid.table.update(cx, |table, cx| {
            let col = table.delegate().table_col(0);
            table.set_selected_cell(row, col, cx)
        });
        Some(name)
    }

    pub fn indexes_known(&self) -> Option<&[DocumentIndex]> {
        self.details.indexes_read()
    }

    pub fn index_facts(&self, name: &str) -> IndexFacts {
        let others = self.details.indexes().iter();
        IndexFacts {
            size: self.details.size_of_index(name).map(size),
            documents: self.documents_about(),
            others: others.filter(|it| it.name != name).cloned().collect(),
        }
    }

    /// About how many documents the collection has.
    pub fn documents_about(&self) -> Option<u64> {
        self.details.documents().or(self.about)
    }

    /// What reads and writes the texts of the database; `None` until that is known.
    pub fn document_texts(&self) -> Option<&DocumentTexts> {
        self.filter.texts()
    }

    /// The keys that an index may be on, with the kind of each: those of the documents read, then
    /// those of the other indexes.
    pub fn index_keys(cx: &mut Context<Self>) -> NamesNow {
        let view = cx.entity().downgrade();
        Rc::new(move |cx| {
            let Some(view) = view.upgrade() else {
                return Vec::new();
            };
            let view = view.read(cx);
            let read = view.filter.keys().iter().filter_map(|key| {
                let path = key.path.as_ref()?;
                Some((path.join("."), key.type_name.clone()))
            });
            let indexed = view.details.indexes().iter().flat_map(|index| &index.keys);
            let indexed = indexed.map(|key| (key.path.clone(), String::new()));
            let mut seen = HashSet::new();
            let names = read.chain(indexed);
            names
                .filter(|(name, _)| seen.insert(name.clone()))
                .collect()
        })
    }

    /// The condition typed for an index; `None` for one that keeps every document.
    pub fn read_index_condition(&self, text: &str) -> Result<Option<DocumentBytes>, SharedString> {
        let Some(texts) = self.filter.texts() else {
            return Ok(None);
        };
        let read = texts.read_filter(text);
        read.map_err(|problem| text_problem(&problem, false).text)
    }

    /// What the condition of an index is suggested.
    pub fn index_condition_keys(cx: &mut Context<Self>) -> DocumentKeysNow {
        known_keys(DocumentPart::Filter, cx)
    }
}

/// `730 days`, `1 hour`, in the largest unit that divides the time.
pub fn index_age(seconds: u64) -> String {
    const DAY: u64 = 86_400;
    match seconds {
        DAY => t!("indexes.day").into(),
        seconds if seconds % DAY == 0 => {
            t!("indexes.of_days", days = count((seconds / DAY) as usize)).into()
        }
        seconds => span(Duration::from_secs(seconds)),
    }
}

/// Why this index can never be dropped, whatever the connection.
pub fn index_off(index: &str) -> Option<SharedString> {
    (index == OF_IDS).then(|| t!("indexes.never").into())
}

/// Creating one.
impl DocumentsView {
    /// The connection for a dialog about an index; the one of Properties, when that is opening.
    fn index_connection(
        &mut self,
        saved: &SavedConnection,
        cx: &mut Context<Self>,
    ) -> Task<Result<DocumentsHandle, SharedString>> {
        const LOOK_AGAIN: Duration = Duration::from_millis(50);
        let saved = saved.clone();
        cx.spawn(async move |this, cx| {
            let stopped = |_| SharedString::from(t!("connection.engine_stopped"));
            loop {
                let connecting = this.read_with(cx, |this, _| {
                    this.properties.work.is_some() && this.properties.documents.is_none()
                });
                if !connecting.map_err(stopped)? {
                    break;
                }
                cx.background_executor().timer(LOOK_AGAIN).await;
            }
            let connected = this.update(cx, |this, cx| this.connection_now(&saved, cx));
            connected.map_err(stopped)?.await
        })
    }

    /// Looks for what is in the way of `index`, and counts the documents that the server would
    /// delete by it. Nothing is written.
    pub fn review_index(
        &mut self,
        index: NewDocumentIndex,
        saved: &SavedConnection,
        cx: &mut Context<Self>,
    ) -> Task<Result<ReviewedIndex, SharedString>> {
        if let Some(why) = self.indexes_off(saved.config.read_only) {
            return Task::ready(Err(why));
        }
        let Some(collection) = self.collection.clone() else {
            return Task::ready(Err(t!("documents.not_listed").into()));
        };
        let asked = AskedIndex {
            name: self.name(),
            collection,
            server: saved.name.clone(),
            index: index.clone(),
        };
        let connecting = self.index_connection(saved, cx);
        cx.spawn(async move |this, cx| {
            let documents = connecting.await?;
            let preparing = this.update(cx, |_, cx| {
                on_runtime(cx, || documents.prepare_index(asked))
            });
            let preparing =
                preparing.map_err(|_| SharedString::from(t!("connection.engine_stopped")))?;
            let plan = preparing.await.map_err(said)?;
            Ok(ReviewedIndex {
                plan,
                index,
                documents,
            })
        })
    }

    /// Has the server create what the user read and agreed to; `typed` is the name typed, where it
    /// asks for one.
    pub fn create_index(
        &mut self,
        reviewed: &ReviewedIndex,
        typed: Option<&str>,
        saved: &SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), SharedString> {
        if let Some(why) = self.indexes_off(saved.config.read_only) {
            return Err(why);
        }
        let ReviewedIndex {
            plan,
            index,
            documents,
        } = reviewed;
        let run = on_runtime(cx, || documents.create_index(plan, typed)).map_err(said)?;
        if let Some(recorder) = Recorder::new(Target::of(saved), cx) {
            recorder.index_made(
                plan.collection().clone(),
                plan.command().to_owned(),
                SystemTime::now(),
                run.clone(),
            );
        }
        let id = self.indexes.next();
        let ending = run.clone();
        let end = cx.spawn_in(window, async move |this, cx| {
            let end = ending.end().await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.index_ended(id, end, window, cx);
            });
        });
        self.indexes.go_on();
        if let (Some(0), Some(after)) = (plan.expired(), index.expires_after_seconds) {
            let text = match after {
                0 => t!("indexes.none_expired"),
                after => t!("indexes.none_older", age = index_age(after)),
            };
            let id = self.indexes.next();
            self.indexes.told.push(Told {
                id,
                tone: Tone::Info,
                text: text.into(),
                offer: None,
                passing: true,
            });
        }
        self.indexes.runs.push(Making {
            id,
            index: index.clone(),
            name: plan.index().to_owned(),
            run,
            _end: end,
        });
        self.index_work_changed(window, cx);
        Ok(())
    }

    fn index_ended(
        &mut self,
        id: usize,
        end: Result<IndexEnd, Error>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.indexes.runs.retain(|making| making.id != id);
        let (tone, text) = match &end {
            Ok(end) => made(end),
            Err(error) => (Tone::Err, said(error)),
        };
        let offer = match &end {
            Ok(Err(stopped)) => match (&stopped.why, stopped.duplicates()) {
                (_, Some(filter)) => Some(Offer::ShowThem(filter.to_owned())),
                (IndexStop::Lost(_), _) => Some(Offer::ReadAgain),
                _ => None,
            },
            _ => None,
        };
        self.tell_index(tone, text, offer, window, cx);
    }

    /// One less is under way: says what became of it, and reads what the server has now.
    fn tell_index(
        &mut self,
        tone: Tone,
        text: SharedString,
        offer: Option<Offer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.indexes.next();
        cx.emit(IndexEnded(tone, text.clone()));
        self.indexes.told.push(Told {
            id,
            tone,
            text,
            offer,
            passing: tone == Tone::Ok,
        });
        self.index_work_changed(window, cx);
        self.read_indexes_again(window, cx);
    }

    /// The runs of the tab that nobody stopped, each with the name of its index.
    pub fn index_runs(&self) -> Vec<(String, IndexRun)> {
        let runs = self.indexes.runs.iter();
        let runs = runs.filter(|making| !making.run.progress().borrow().stopping);
        runs.map(|making| (making.name.clone(), making.run.clone()))
            .collect()
    }

    /// Stop of the row of an index being built.
    pub fn stop_index(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(making) = self.indexes.run_of(name) {
            making.run.stop();
            return self.show_index_work(cx);
        }
        let there = self.collection.clone().zip(self.index_named(name).cloned());
        let (Some((collection, index)), Some(documents)) =
            (there, self.properties.documents.clone())
        else {
            return;
        };
        let Some(target) = self.indexes.read_over.as_ref().map(|it| it.target.clone()) else {
            return;
        };
        let of = self.name();
        let asked = AskedDrop {
            name: of.clone(),
            collection: collection.clone(),
            server: target.name.clone(),
            index,
            production: false,
        };
        // Only its texts are used: nothing is sent by it.
        let written = documents.prepare_drop(asked);
        let stopping = documents.stop_index(&of, &collection, &target.name, name);
        let end = cx.global::<EngineBridge>().spawn_to_the_end(stopping);
        if let (Some(recorder), Ok(plan)) = (Recorder::new(target, cx), written) {
            let end = heard(end.clone());
            recorder.index_dropped(of, plan.for_history(), SystemTime::now(), end);
        }
        let stopped = name.to_owned();
        let task = cx.spawn_in(window, async move |this, cx| {
            let Some(end) = heard(end).await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.indexes.found.retain(|found| found.name != stopped);
                let (tone, text) = match end {
                    Ok(()) => (Tone::Info, t!("indexes.stopped", index = stopped).into()),
                    Err(error @ DropError::NotBuilding(_)) => (Tone::Info, said(error)),
                    Err(error) => (Tone::Err, said(error)),
                };
                this.tell_index(tone, text, None, window, cx);
            });
        });
        if let Some(found) = self.indexes.found.iter_mut().find(|it| it.name == name) {
            found.stopping = Some(task);
        }
        self.show_index_work(cx);
    }
}

/// How the end of a run is told.
pub(crate) fn made(end: &IndexEnd) -> (Tone, SharedString) {
    match end {
        Ok(done) => (Tone::Ok, done.told(&time(done.elapsed)).into()),
        Err(stopped) => {
            let tone = match stopped.why {
                IndexStop::Stopped | IndexStop::Lost(AfterLoss::GoesOn) => Tone::Info,
                _ => Tone::Err,
            };
            (tone, said(stopped))
        }
    }
}

/// Dropping one.
impl DocumentsView {
    /// The commands that drop `index` and make it again. Nothing is sent.
    pub fn review_drop(
        &mut self,
        index: DocumentIndex,
        production: bool,
        saved: &SavedConnection,
        cx: &mut Context<Self>,
    ) -> Task<Result<ReviewedDrop, SharedString>> {
        if let Some(why) = self.drop_index_off(&index.name, saved.config.read_only) {
            return Task::ready(Err(why));
        }
        let Some(collection) = self.collection.clone() else {
            return Task::ready(Err(t!("documents.not_listed").into()));
        };
        let asked = AskedDrop {
            name: self.name(),
            collection,
            server: saved.name.clone(),
            index,
            production,
        };
        let connecting = self.index_connection(saved, cx);
        cx.spawn(async move |_, _| {
            let documents = connecting.await?;
            let plan = documents.prepare_drop(asked).map_err(said)?;
            Ok(ReviewedDrop { plan, documents })
        })
    }

    /// Drops what the user read and agreed to.
    pub fn drop_index(
        &mut self,
        reviewed: &ReviewedDrop,
        typed: Option<&str>,
        saved: &SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), SharedString> {
        let ReviewedDrop { plan, documents } = reviewed;
        let name = plan.index().name.clone();
        if let Some(why) = self.drop_index_off(&name, saved.config.read_only) {
            return Err(why);
        }
        let dropping = documents.drop_index(plan, typed);
        let end = cx.global::<EngineBridge>().spawn_to_the_end(dropping);
        if let Some(recorder) = Recorder::new(Target::of(saved), cx) {
            let end = heard(end.clone());
            let end = async move { Some(end.await?.map(|_| ())) };
            let command = plan.for_history();
            recorder.index_dropped(plan.collection().clone(), command, SystemTime::now(), end);
        }
        let id = self.indexes.next();
        let task = cx.spawn_in(window, async move |this, cx| {
            let Some(end) = heard(end).await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.index_dropped(id, end, window, cx);
            });
        });
        self.indexes.go_on();
        self.indexes.dropping.push(Dropping {
            id,
            name,
            _end: task,
        });
        self.index_work_changed(window, cx);
        Ok(())
    }

    fn index_dropped(
        &mut self,
        id: usize,
        end: Result<IndexDropped, DropError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.indexes.dropping.retain(|dropping| dropping.id != id);
        let (tone, text) = match end {
            Ok(dropped) => {
                if let Some(left) = dropped.left {
                    self.details.set_indexes(left);
                    cx.emit(IndexesRead);
                }
                let text = t!("indexes.dropped", index = dropped.index);
                (Tone::Ok, text.into())
            }
            Err(error @ DropError::Gone(_)) => (Tone::Info, said(error)),
            Err(error) => (Tone::Err, said(error)),
        };
        self.tell_index(tone, text, None, window, cx);
    }
}

/// The rows of the indexes that something is being done to.
impl DocumentsView {
    /// Those that the server was building when Properties was read, but for the runs of this tab.
    pub(super) fn found_building(&mut self, building: Vec<IndexBuilding>) {
        let now = Instant::now();
        let mut before = std::mem::take(&mut self.indexes.found);
        for of in building {
            let known = self.index_named(&of.name).is_some();
            if !known || self.indexes.run_of(&of.name).is_some() {
                continue;
            }
            let was = before.iter().position(|found| found.name == of.name);
            let was = was.map(|at| before.swap_remove(at));
            self.indexes.found.push(Found {
                percent: of.percent.max(was.as_ref().and_then(|was| was.percent)),
                since: now.checked_sub(of.running).unwrap_or(now),
                unseen: false,
                stopping: was.and_then(|was| was.stopping),
                name: of.name,
            });
        }
        // One being stopped is told of when that ends, whether the server still names it or not.
        let stopping = before.into_iter().filter(|found| found.stopping.is_some());
        self.indexes.found.extend(stopping);
    }

    /// The rows are others now, or say something else.
    fn index_work_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_indexes(window, cx);
        self.follow_indexes(window, cx);
        cx.notify();
    }

    /// The rows of the indexes that the server does not list yet: a run has only just begun.
    pub(super) fn indexes_to_come(&self, columns: usize) -> Vec<Vec<Value>> {
        let mut rows: Vec<Vec<Value>> = Vec::new();
        for making in &self.indexes.runs {
            let is_there = |row: &Vec<Value>| row.first() == Some(&text(&making.name));
            if self.index_named(&making.name).is_some() || rows.iter().any(is_there) {
                continue;
            }
            let mut row = vec![
                text(&making.name),
                text(&keys_text(&making.index.keys)),
                yes(making.index.unique),
            ];
            row.resize(columns, Value::Null);
            rows.push(row);
        }
        rows
    }

    /// `row` as the grid shows it: what is done to its index stands in the place of its last
    /// cells.
    pub(super) fn index_row(&self, mut row: Vec<Value>) -> Vec<Value> {
        let work = match row.first() {
            Some(Value::Text(name)) => self.indexes.stands_for(name),
            _ => None,
        };
        if let Some(work) = work {
            row[OPTIONS] = work;
            row[OPTIONS + 1..].fill(Value::Null);
        }
        row
    }

    pub(super) fn index_work(
        &self,
        rows: &[Vec<Value>],
        cx: &Context<Self>,
    ) -> BTreeMap<usize, RowWork> {
        let work = rows.iter().enumerate().filter_map(|(ix, row)| {
            let Some(Value::Text(name)) = row.first() else {
                return None;
            };
            Some((ix, self.work_of(name, cx)?))
        });
        work.collect()
    }

    fn work_of(&self, name: &str, cx: &Context<Self>) -> Option<RowWork> {
        let work = |text: SharedString| RowWork {
            from: OPTIONS,
            text,
            done: None,
            time: SharedString::default(),
            stop: None,
        };
        if self.indexes.is_dropping(name) {
            return Some(work(t!("indexes.dropping").into()));
        }
        let (percent, since, stopping) = match self.indexes.run_of(name) {
            Some(making) => {
                let progress = *making.run.progress().borrow();
                (progress.percent, making.run.elapsed(), progress.stopping)
            }
            None => {
                let mut found = self.indexes.found.iter();
                let found = found.find(|found| found.name == name)?;
                if found.unseen {
                    return Some(work(t!("indexes.was_building").into()));
                }
                let stopping = found.stopping.is_some();
                (found.percent, found.since.elapsed(), stopping)
            }
        };
        let read_only = self
            .indexes
            .read_over
            .as_ref()
            .is_some_and(|it| it.read_only);
        let may_stop = !read_only || self.indexes.run_of(name).is_some();
        let view = cx.entity().downgrade();
        let of = name.to_owned();
        let stop = may_stop.then(|| Stop {
            stopping,
            on_stop: Rc::new(move |window, cx| {
                let _ = view.update(cx, |view, cx| view.stop_index(&of, window, cx));
            }),
        });
        let shown = percent.filter(|_| !stopping);
        Some(RowWork {
            done: shown.map(|percent| f32::from(percent) / 100.),
            time: long_time(since).into(),
            stop,
            ..work(match stopping {
                true => t!("indexes.stopping").into(),
                false => building(percent),
            })
        })
    }

    fn show_index_work(&mut self, cx: &mut Context<Self>) {
        if let Some(grid) = self.details.index_grid() {
            let work = self.index_work(grid.rows(), cx);
            grid.set_work(work, cx);
        }
        cx.notify();
    }

    /// Draws the times again while there is something to follow, and asks the server about the
    /// indexes that no run follows, as long as Properties shows them.
    pub(super) fn follow_indexes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.indexes.follows || !self.indexes.is_at_work() {
            return;
        }
        self.indexes.follows = true;
        self.indexes._following = Some(cx.spawn_in(window, async move |this, cx| {
            let mut asked_at = Instant::now();
            loop {
                cx.background_executor().timer(DRAW_EVERY).await;
                let next = this.update(cx, |this, cx| {
                    this.show_index_work(cx);
                    this.indexes.follows = this.indexes.is_at_work();
                    let due = asked_at.elapsed() >= ASK_EVERY;
                    let asking = due.then(|| this.ask_building(cx)).flatten();
                    this.indexes.follows.then_some(asking)
                });
                let Ok(Some(asking)) = next else {
                    return;
                };
                if let Some(asking) = asking {
                    let answer = asking.await;
                    asked_at = Instant::now();
                    let came = this.update_in(cx, |this, window, cx| match answer {
                        Ok(Ok(building)) => this.building_came(building, window, cx),
                        Ok(Err(error)) if connect::is_lost(&error) => {
                            this.indexes.lose_sight();
                            let documents = this.properties.documents.take();
                            connect::close_readers(documents, cx);
                            this.index_work_changed(window, cx);
                        }
                        _ => {}
                    });
                    if came.is_err() {
                        return;
                    }
                }
            }
        }));
    }

    fn ask_building(
        &self,
        cx: &App,
    ) -> Option<tokio::task::JoinHandle<Result<Vec<IndexBuilding>, Error>>> {
        let shown = self.record.page == DocumentsPage::Properties;
        let seen = self.indexes.found.iter().any(|found| !found.unseen);
        if !shown || !seen || self.properties.work.is_some() {
            return None;
        }
        let (documents, name) = (self.properties.documents.clone()?, self.name());
        let asking = async move { documents.building(&name).await };
        Some(cx.global::<EngineBridge>().spawn(asking))
    }

    fn building_came(
        &mut self,
        building: Vec<IndexBuilding>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let names = |found: &[Found]| -> Vec<String> {
            found.iter().map(|found| found.name.clone()).collect()
        };
        let before = names(&self.indexes.found);
        self.found_building(building);
        self.index_work_changed(window, cx);
        let now = names(&self.indexes.found);
        // One is ready, or someone dropped it: the list says which.
        if before.iter().any(|name| !now.contains(name)) {
            self.read_indexes_again(window, cx);
        }
    }

    /// Reads Properties again without being asked, over the connection it has. Without one it stays
    /// as it is: Read Again connects.
    fn read_indexes_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(documents) = self.properties.documents.clone() else {
            return;
        };
        self.indexes.again = self.properties.work.is_some();
        if !self.indexes.again && self.details.is_read() {
            self.begin_properties(Ok(documents), window, cx);
        }
    }

    /// Properties was read, or could not be.
    pub(super) fn indexes_read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.follow_indexes(window, cx);
        cx.emit(IndexesRead);
        if std::mem::take(&mut self.indexes.again) {
            self.read_indexes_again(window, cx);
        }
    }

    fn close_index_line(&mut self, id: usize, cx: &mut Context<Self>) {
        self.indexes.told.retain(|told| told.id != id);
        cx.notify();
    }

    /// Show Them: the documents that keep an index from being unique, at Data.
    fn show_duplicates(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let told = self.indexes.told.iter().find(|told| told.id == id);
        let Some(Offer::ShowThem(filter)) = told.and_then(|told| told.offer.as_ref()) else {
            return;
        };
        let filter = filter.clone();
        self.wake();
        self.replace_filter(filter, None, window, cx);
        self.set_page(DocumentsPage::Data, window, cx);
        self.read_again(cx);
    }
}

/// Over Properties: what became of the indexes.
pub(super) fn lines(view: &DocumentsView, cx: &Context<MainWindow>) -> Vec<AnyElement> {
    let told = view.indexes.told.iter();
    told.map(|told| told_line(view, told, cx)).collect()
}

fn told_line(view: &DocumentsView, told: &Told, cx: &Context<MainWindow>) -> AnyElement {
    let id = told.id;
    let button = |name: &'static str, label: std::borrow::Cow<'static, str>| {
        small_button((name, id), None, label.into(), cx)
    };
    let offer = told.offer.as_ref().map(|offer| match offer {
        Offer::ShowThem(_) => {
            let show = button("index-show", t!("indexes.show_them"));
            let show = show.on_click(cx.listener(move |this, _, window, cx| {
                this.with_documents(window, cx, |view, window, cx| {
                    view.show_duplicates(id, window, cx)
                })
            }));
            ui::button::off(show, view.is_over())
        }
        Offer::ReadAgain => {
            let again = button("index-read-again", t!("properties.read_again"));
            let again =
                again.on_click(cx.listener(|this, _, window, cx| this.run_page(window, cx)));
            ui::button::off(again, view.is_over() || view.properties.work.is_some())
        }
    });
    let close = button("index-line-close", t!("toast.close"));
    let close = close.on_click(cx.listener(move |this, _, _, cx| {
        if let Some(view) = this.active_documents().cloned() {
            view.update(cx, |view, cx| view.close_index_line(id, cx));
        }
    }));
    let buttons = offer.into_iter().chain([close]).collect();
    let icon = MessageIcon::of(told.tone);
    message_row(
        ("index-told", id),
        told.tone,
        icon,
        told.text.clone(),
        None,
        buttons,
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::{building, index_age, index_off};

    #[test]
    fn an_age_is_in_the_largest_unit_that_divides_it() {
        assert_eq!(index_age(63_072_000), "730 days");
        assert_eq!(index_age(86_400), "1 day");
        assert_eq!(index_age(172_800), "2 days");
        assert_eq!(index_age(90_000), "25 hours");
        assert_eq!(index_age(3_600), "1 hour");
        assert_eq!(index_age(5_400), "90 minutes");
        assert_eq!(index_age(86_401), "86401 seconds");
        assert_eq!(index_age(2_147_472_000), "24,855 days");
    }

    #[test]
    fn a_server_that_does_not_say_how_far_it_is_has_no_percentage() {
        assert_eq!(building(Some(0)), "Building · 0%");
        assert_eq!(building(None), "Building");
    }

    #[test]
    fn only_the_index_of_the_ids_is_never_dropped() {
        assert!(index_off("_id_").is_some());
        assert!(index_off("_id_1").is_none());
    }
}
