//! A change of every document that the filter of Data keeps: why it can't be made now, the run, how
//! it ended, and the documents of the grid read again after it. It is written over a connection of
//! its own, so the tab goes on reading meanwhile, and Disconnect does not stop it.

use std::ops::Range;
use std::sync::Arc;
use std::time::SystemTime;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::*;
use qd_core::{
    BulkChange, BulkWork, ChangeProblem, CollectionKind, CollectionName, DocumentBytes, Error,
};
use qd_engine::{
    Bulk, BulkEnd, BulkError, BulkLook, BulkPlan, BulkProgress, BulkRun, BulkStop, BulkWay,
    DocumentsHandle, Doubt, MOST_READ_AGAIN, Verb,
};
use qd_export::value_text;
use qd_store::{BulkWrite, DocumentsPage, DocumentsWrite, SavedConnection};
use rust_i18n::t;

use super::filter::known_keys;
use super::{DocumentsView, Ended};
use crate::bridge::EngineBridge;
use crate::connect;
use crate::grid::{Now, ResultGrid, Side, numeric};
use crate::history::{Recorder, Target};
use crate::reading::Work;
use crate::result::{Icon as MessageIcon, count, time};
use crate::result_view::{Table, message_row, small_button};
use crate::suggest::{DocumentKeysNow, DocumentPart};
use crate::tab::RunEnd;
use crate::theme::{ICON_SM, TEXT_SM, color, tokens};
use crate::ui::{self, Tone};
use crate::window::MainWindow;

/// How many documents are read again at once: the grid shows each part as it comes.
const READ_AT_ONCE: usize = 1_000;

/// A run ended, or what became of one is known now.
pub struct BulkEnded;

impl EventEmitter<BulkEnded> for DocumentsView {}

/// The filter that a change goes by: the one that ran, so that the user has seen what it finds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RanFilter {
    pub text: SharedString,
    /// It leaves documents out.
    pub filters: bool,
    /// The FILTER field holds another one, which has not run.
    pub other_typed: bool,
}

/// The documents being found for the user to read what would be done to them.
pub struct Looking {
    pub look: BulkLook,
    pub documents: DocumentsHandle,
}

/// A key of a document found.
pub struct SampledCell {
    pub name: String,
    /// `None` when the document does not have it.
    pub text: Option<String>,
    pub number: bool,
}

/// A run under way, and how far it is.
#[derive(Clone, Copy)]
pub struct Changing {
    pub verb: Verb,
    pub way: BulkWay,
    pub progress: BulkProgress,
}

/// What the user read, and the connection that it was read over.
#[derive(Clone)]
pub struct Looked {
    pub plan: Arc<BulkPlan>,
    pub documents: DocumentsHandle,
}

#[derive(Default)]
pub(super) struct Bulks {
    under_way: Option<UnderWay>,
    /// How the last one ended, until the user is through with it.
    told: Option<Told>,
    /// The documents of the grid, read again after a run.
    reading: Option<Task<()>>,
    /// Those that left the grid, read as it scrolls to them.
    coming: Option<Task<()>>,
}

struct UnderWay {
    job: Job,
    /// `None` while the server is asked what became of the last group.
    run: Option<BulkRun>,
    work: Work,
}

#[derive(Clone)]
struct Job {
    documents: DocumentsHandle,
    name: CollectionName,
    verb: Verb,
    way: BulkWay,
    write: DocumentsWrite,
    of: u64,
    recorder: Option<Recorder>,
}

struct Told {
    job: Job,
    what: What,
    /// The documents of the grid could not be read again.
    stale: bool,
}

enum What {
    End(BulkEnd),
    /// Why nothing began.
    Not(SharedString),
}

impl Told {
    fn text(&self) -> SharedString {
        match &self.what {
            What::End(Ok(done)) => done.told(&time(done.elapsed)).into(),
            What::End(Err(stopped)) => stopped.to_string().into(),
            What::Not(why) => why.clone(),
        }
    }

    /// Nothing is left to do about it: the next run of the tab takes its place.
    fn is_done(&self) -> bool {
        matches!(self.what, What::End(Ok(_)))
    }

    fn tone(&self) -> Tone {
        match &self.what {
            What::End(Ok(done)) if done.count.changed == 0 => Tone::Info,
            What::End(Ok(_)) => Tone::Ok,
            What::End(Err(stopped)) => match (&stopped.why, stopped.doubt) {
                (BulkStop::Cancelled | BulkStop::Lost { asked: true }, Doubt::None) => Tone::Info,
                _ => Tone::Err,
            },
            What::Not(_) => Tone::Err,
        }
    }

    /// The filter that finds the document the server refused.
    fn refused(&self) -> Option<&str> {
        match &self.what {
            What::End(Err(stopped)) => match &stopped.why {
                BulkStop::Document(Some(which), _) => Some(&which.filter),
                _ => None,
            },
            _ => None,
        }
    }
}

/// What the engine begins here and now, and not when its runtime comes to it.
pub(super) fn on_runtime<T>(cx: &App, begin: impl FnOnce() -> T) -> T {
    let runtime = cx.global::<EngineBridge>().runtime();
    let _in = runtime.enter();
    begin()
}

fn said(error: BulkError) -> SharedString {
    error.to_string().into()
}

/// What stands in the way of a change.
impl DocumentsView {
    /// Why the documents that the filter keeps can't be changed all at once now.
    pub fn bulk_off(&self, read_only: bool, cx: &App) -> Option<SharedString> {
        let name = &self.record.collection;
        if self.deleted {
            return Some(t!("table.no_connection").into());
        }
        if self.outlives() {
            return Some(t!("gone.nothing_to_change").into());
        }
        if read_only {
            return Some(t!("bulk.read_only").into());
        }
        let of_the_kind = match self.kind() {
            Some(CollectionKind::Collection) => None,
            Some(CollectionKind::View { on: Some(on) }) => {
                Some(t!("bulk.view_on", name = name, on = on))
            }
            Some(CollectionKind::View { on: None }) => Some(t!("bulk.view", name = name)),
            Some(CollectionKind::TimeSeries) => Some(t!("bulk.time_series", name = name)),
            None if self.data.shown.is_some() => Some(t!("documents.not_listed")),
            None => None,
        };
        if let Some(why) = of_the_kind {
            return Some(why.into());
        }
        if let Some(why) = self.write_off(cx) {
            return Some(why);
        }
        if self.data.work.is_some() {
            return Some(t!("bulk.reading").into());
        }
        let nothing = self.data.shown.is_none();
        nothing.then(|| t!("bulk.not_read").into())
    }

    /// Another write is under way, or edits wait for one.
    fn write_off(&self, cx: &App) -> Option<SharedString> {
        if let Some(under_way) = &self.bulk.under_way {
            return Some(match under_way.job.verb {
                Verb::Update => t!("bulk.updating_now").into(),
                Verb::Delete => t!("bulk.deleting_now").into(),
            });
        }
        if self.is_saving() {
            return Some(t!("bulk.saving_now").into());
        }
        if self.bulk.reading.is_some() {
            return Some(t!("bulk.reading_again").into());
        }
        match self.unsaved_rows(cx) {
            0 if self.has_edits(cx) => Some(t!("bulk.unsaved_one").into()),
            0 => None,
            1 => Some(t!("bulk.unsaved_one").into()),
            rows => Some(t!("bulk.unsaved", documents = count(rows)).into()),
        }
    }

    pub fn ran_filter(&self, cx: &App) -> Option<RanFilter> {
        let sent = &self.data.shown.as_ref()?.sent;
        let line = |text: String| self.one_line(text).trim().to_owned();
        let (ran, typed) = (line(sent.text.clone()), line(self.filter.field.text(cx)));
        Some(RanFilter {
            other_typed: ran != typed,
            filters: sent.filter.is_some(),
            text: ran.into(),
        })
    }

    /// The items of the menu speak of all documents, and not of those that match.
    pub fn changes_all(&self) -> bool {
        let shown = self.data.shown.as_ref();
        shown.is_none_or(|shown| shown.sent.filter.is_none())
    }

    /// What the text of a change is suggested.
    pub fn change_keys(cx: &mut Context<Self>) -> DocumentKeysNow {
        known_keys(DocumentPart::Change, cx)
    }

    /// The text of a change as the driver reads it. Nothing is sent.
    pub fn read_change(&self, text: &str) -> Result<BulkChange, ChangeProblem> {
        match self.filter.texts() {
            Some(texts) => texts.read_change(text),
            // Without a driver for the database there are no documents either.
            None => Err(ChangeProblem {
                at: 0..0,
                empty: true,
                said: String::new(),
            }),
        }
    }

    /// `document` as the columns of the grid would show it.
    pub fn sampled(&self, document: &DocumentBytes) -> Vec<SampledCell> {
        let shown = self.data.shown.as_ref();
        let alone = shown.and_then(|shown| shown.run.buffer().alone(document.clone()));
        let Some(alone) = alone else {
            return Vec::new();
        };
        let rows = alone.rows(0..1);
        let Some(values) = rows.get(0) else {
            return Vec::new();
        };
        let mut scratch = String::new();
        let cells = alone.document_columns().iter().zip(values).enumerate();
        let cells = cells.map(|(col, (column, value))| {
            let there = !rows.is_missing(0, col);
            SampledCell {
                name: column.name(),
                text: there.then(|| value_text(value, &mut scratch).to_owned()),
                number: numeric(value),
            }
        });
        cells.collect()
    }
}

/// The run.
impl DocumentsView {
    /// Finds the documents that `work` is about. Nothing is written.
    pub fn look(
        &mut self,
        work: BulkWork,
        production: bool,
        saved: &SavedConnection,
        cx: &mut Context<Self>,
    ) -> Task<Result<Looking, SharedString>> {
        let shown = self.data.shown.as_ref().zip(self.collection.clone());
        let Some((shown, collection)) = shown else {
            return Task::ready(Err(t!("bulk.not_read").into()));
        };
        let bulk = Bulk {
            name: self.name(),
            collection,
            server: saved.name.clone(),
            filter: shown.sent.filter.clone(),
            work,
            production,
        };
        let connecting = self.connection_now(saved, cx);
        cx.spawn(async move |this, cx| {
            let documents = connecting.await?;
            let look = this.update(cx, |_, cx| {
                on_runtime(cx, || documents.prepare_bulk(bulk)).map_err(said)
            });
            let look = look.map_err(|_| SharedString::from(t!("connection.engine_stopped")))??;
            Ok(Looking { look, documents })
        })
    }

    /// Writes what the user read and agreed to; `typed` is the name typed, where it asks for one.
    pub fn run_bulk(
        &mut self,
        looked: &Looked,
        typed: Option<&str>,
        saved: &SavedConnection,
        cx: &mut Context<Self>,
    ) -> Result<(), SharedString> {
        if let Some(why) = self.bulk_off(saved.config.read_only, cx) {
            return Err(why);
        }
        let Looked { plan, documents } = looked;
        let run = on_runtime(cx, || documents.run_bulk(plan, typed)).map_err(said)?;
        let of = plan.count() as u64;
        let job = Job {
            documents: documents.clone(),
            name: plan.collection().clone(),
            verb: plan.verb(),
            way: plan.way(),
            write: DocumentsWrite {
                name: plan.collection().clone(),
                command: plan.command().to_owned(),
                bulk: Some(BulkWrite {
                    deletes: plan.verb() == Verb::Delete,
                    of,
                }),
                index: None,
                whole: false,
            },
            of,
            recorder: Recorder::new(Target::of(saved), cx),
        };
        self.follow_run(job, run, cx);
        Ok(())
    }

    /// Continue: the documents left, that which the server refused first.
    pub fn continue_bulk(&mut self, cx: &mut Context<Self>) {
        if self.write_off(cx).is_some() {
            return;
        }
        let Some(told) = self.bulk.told.take() else {
            return;
        };
        let job = told.job;
        match on_runtime(cx, || job.documents.continue_bulk()) {
            Ok(run) => self.follow_run(job, run, cx),
            Err(error) => self.not_begun(job, error, cx),
        }
    }

    /// Check Again: what became of the last group. Nothing is sent again.
    pub fn check_bulk(&mut self, cx: &mut Context<Self>) {
        if self.write_off(cx).is_some() {
            return;
        }
        let Some(told) = self.bulk.told.take() else {
            return;
        };
        let job = told.job;
        let started_at = SystemTime::now();
        let asking = on_runtime(cx, || job.documents.check_bulk());
        let asking = cx.global::<EngineBridge>().spawn(asking);
        let task = cx.spawn(async move |this, cx| {
            let answer = asking.await;
            let _ = this.update(cx, |this, cx| {
                let Some(UnderWay { job, .. }) = this.bulk.under_way.take() else {
                    return;
                };
                match answer {
                    Ok(Ok(end)) => {
                        if let Some(recorder) = &job.recorder {
                            let known = std::future::ready(Some(end.clone()));
                            recorder.documents_changed(job.write.clone(), started_at, known);
                        }
                        this.bulk_ended(job, end, cx);
                    }
                    Ok(Err(error)) => this.not_begun(job, error, cx),
                    Err(_) => this.not_begun(job, BulkError::Query(stopped()), cx),
                }
            });
        });
        self.begin(job, None, task, cx);
    }

    fn follow_run(&mut self, job: Job, run: BulkRun, cx: &mut Context<Self>) {
        if let Some(recorder) = &job.recorder {
            let run = run.clone();
            let end = async move { run.end().await.ok() };
            recorder.documents_changed(job.write.clone(), SystemTime::now(), end);
        }
        let ending = run.clone();
        let task = cx.spawn(async move |this, cx| {
            let end = ending.end().await;
            let _ = this.update(cx, |this, cx| {
                let Some(UnderWay { job, .. }) = this.bulk.under_way.take() else {
                    return;
                };
                match end {
                    Ok(end) => this.bulk_ended(job, end, cx),
                    Err(error) => this.not_begun(job, BulkError::Query(error), cx),
                }
            });
        });
        self.begin(job, Some(run), task, cx);
    }

    fn begin(&mut self, job: Job, run: Option<BulkRun>, task: Task<()>, cx: &mut Context<Self>) {
        self.bulk.told = None;
        if let Some(shown) = &self.data.shown {
            shown.table.update(cx, |table, cx| {
                table.delegate_mut().edit.notice = None;
                cx.notify();
            });
        }
        let work = Work::new(String::new(), task, cx);
        self.bulk.under_way = Some(UnderWay { job, run, work });
        cx.notify();
    }

    fn not_begun(&mut self, job: Job, error: BulkError, cx: &mut Context<Self>) {
        self.bulk.told = Some(Told {
            job,
            what: What::Not(said(error)),
            stale: false,
        });
        cx.emit(BulkEnded);
        cx.notify();
    }

    fn bulk_ended(&mut self, job: Job, end: BulkEnd, cx: &mut Context<Self>) {
        let untouched = match &end {
            Ok(_) => false,
            Err(stopped) => stopped.doubt == Doubt::None && stopped.count.through() == 0,
        };
        let told = Told {
            job,
            what: What::End(end),
            stale: false,
        };
        let sentence = RunEnd::Told(told.tone(), told.text().into());
        self.bulk.told = Some(told);
        cx.emit(Ended(sentence));
        cx.emit(BulkEnded);
        if !untouched {
            self.filter.count = None;
            // Said of a whole collection only.
            if self.changes_all() {
                self.ask_about(cx);
            }
            self.read_grid_again(cx);
        }
        cx.notify();
    }

    pub(super) fn bulk_work(&self) -> Option<&Work> {
        self.bulk
            .under_way
            .as_ref()
            .map(|under_way| &under_way.work)
    }

    /// Nothing may be typed: a run is under way, or the documents are being read again after it.
    pub(super) fn bulk_holds(&self) -> bool {
        self.bulk.under_way.is_some() || self.bulk.reading.is_some()
    }

    /// The run under way.
    pub fn changing(&self) -> Option<Changing> {
        let under_way = self.bulk.under_way.as_ref()?;
        Some(Changing {
            verb: under_way.job.verb,
            way: under_way.job.way,
            progress: under_way.progress(),
        })
    }

    /// Cancel of the bar, `⌘.` and the title bar: after the group under way.
    pub fn cancel_bulk(&mut self, cx: &mut Context<Self>) {
        let Some(under_way) = &mut self.bulk.under_way else {
            return;
        };
        under_way.work.cancelling = true;
        match &under_way.run {
            Some(run) => run.cancel(),
            None => {
                let documents = under_way.job.documents.clone();
                let asking = async move { documents.cancel_save().await };
                drop(cx.global::<EngineBridge>().spawn(asking));
            }
        }
        cx.notify();
    }

    /// The tab closes, or the app quits: the run stops, and what it did goes into the history.
    pub fn stop_bulk(&mut self) -> Option<BulkRun> {
        let run = self.bulk.under_way.as_ref()?.run.clone()?;
        run.cancel();
        Some(run)
    }

    /// × of the line that says how a run ended: it can't go on after that.
    pub fn close_bulk(&mut self, cx: &mut Context<Self>) {
        if let Some(told) = self.bulk.told.take() {
            told.job.documents.forget_bulk();
            cx.notify();
        }
    }

    /// Show It: the document that the server refused, by its id. The line stays.
    pub fn show_refused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let told = self.bulk.told.as_ref();
        if let Some(filter) = told.and_then(Told::refused).map(str::to_owned) {
            self.replace_filter(filter, None, window, cx);
            self.read_again(cx);
        }
    }

    /// Run reads other documents: a run that is through has nothing more to say.
    pub(super) fn bulk_was_read(&mut self) {
        self.bulk.told.take_if(|told| told.is_done());
        self.bulk.reading = None;
        self.bulk.coming = None;
    }
}

impl UnderWay {
    fn progress(&self) -> BulkProgress {
        match &self.run {
            Some(run) => *run.progress().borrow(),
            None => BulkProgress {
                done: 0,
                of: self.job.of,
                stopping: false,
            },
        }
    }

    fn text(&self) -> String {
        let (name, of) = (&self.job.name, self.job.of);
        let took = time(self.work.since.elapsed());
        if self.run.is_none() {
            return t!("bulk.asking", time = took).into();
        }
        let BulkProgress { done, stopping, .. } = self.progress();
        let (done, all) = (count(done as usize), documents(of));
        let together = self.job.way == BulkWay::Together;
        match (self.job.verb, together) {
            (_, true) if stopping => t!("bulk.stopping", time = took),
            (_, false) if stopping => t!("bulk.stopping_after", done = done, all = all),
            (Verb::Update, true) => {
                t!("bulk.updating_all", all = all, name = name, time = took)
            }
            (Verb::Delete, true) => {
                t!("bulk.deleting_all", all = all, name = name, time = took)
            }
            (Verb::Update, false) => t!("bulk.updating", name = name, done = done, all = all),
            (Verb::Delete, false) => t!("bulk.deleting", name = name, done = done, all = all),
        }
        .into()
    }
}

/// The documents of the grid after a run.
impl DocumentsView {
    /// Reads those around the ones in view again. They stay where they are, whether the filter
    /// still keeps them or not; those that are gone leave the grid, and so do those past the most
    /// that are read again, until the grid scrolls to them.
    fn read_grid_again(&mut self, cx: &mut Context<Self>) {
        self.bulk.coming = None;
        let Some(table) = self.data.shown.as_ref().map(|shown| shown.table.clone()) else {
            return;
        };
        let Some(documents) = self.data.documents.clone() else {
            return self.is_stale(cx);
        };
        let (rows, kept) = ResultGrid::around(table.read(cx), MOST_READ_AGAIN);
        if rows.is_empty() {
            return;
        }
        self.bulk.reading = Some(cx.spawn(async move |this, cx| {
            let mut kept = Some(kept);
            for part in rows.chunks(READ_AT_ONCE) {
                let asking = this.update(cx, |this, cx| {
                    this.ask_again(&table, documents.clone(), part.to_vec(), cx)
                });
                let Ok(asking) = asking else {
                    return;
                };
                let read = asking.await;
                let went = this.update(cx, |this, cx| match read {
                    Ok(now) => {
                        table.update(cx, |table, cx| {
                            ResultGrid::read_all_again(table, part, now, cx)
                        });
                        if let Some(kept) = kept.take() {
                            this.let_go(&table, kept, cx);
                        }
                        true
                    }
                    Err(error) => {
                        this.not_read_again(&error, cx);
                        this.is_stale(cx);
                        false
                    }
                });
                if !matches!(went, Ok(true)) {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.bulk.reading = None;
                cx.notify();
            });
        }));
    }

    /// The documents of these rows as the server has them now.
    fn ask_again(
        &self,
        table: &Table,
        documents: DocumentsHandle,
        rows: Vec<usize>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<Now>, Error>> {
        let grid = table.read(cx).delegate();
        let read = |row: usize| {
            let (buffer, at) = grid.read_of(row)?;
            buffer.document(at)
        };
        let held: Vec<Option<DocumentBytes>> = rows.into_iter().map(read).collect();
        let name = self.name();
        let asking = cx.global::<EngineBridge>().spawn(async move {
            let there: Vec<DocumentBytes> = held.iter().flatten().cloned().collect();
            let mut now = documents.read_all_again(&name, &there).await?.into_iter();
            let compared = held.into_iter().map(|was| match was {
                None => Now::Same,
                Some(was) => match now.next().flatten() {
                    None => Now::Gone,
                    Some(now) if now == was => Now::Same,
                    Some(now) => Now::Is(now),
                },
            });
            Ok(compared.collect())
        });
        cx.spawn(async move |_, _| asking.await.unwrap_or_else(|_| Err(stopped())))
    }

    fn let_go(&mut self, table: &Table, kept: Range<usize>, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        table.update(cx, |table, cx| {
            let ask = move |side, cx: &mut App| {
                let _ = view.update(cx, |view, cx| view.read_back(side, cx));
            };
            ResultGrid::let_go(table, kept, ask, cx);
        });
    }

    /// The grid came to documents that left it.
    fn read_back(&mut self, side: Side, cx: &mut Context<Self>) {
        if self.bulk.coming.is_some() || self.bulk.reading.is_some() {
            return;
        }
        let Some(table) = self.data.shown.as_ref().map(|shown| shown.table.clone()) else {
            return;
        };
        let next = table.read(cx).delegate().next_back(side);
        let documents = self.data.documents.clone().filter(|_| !next.is_empty());
        let Some(documents) = documents else {
            return self.stay_away(&table, cx);
        };
        let rows: Vec<usize> = next.clone().collect();
        let asking = self.ask_again(&table, documents, rows.clone(), cx);
        self.bulk.coming = Some(cx.spawn(async move |this, cx| {
            let read = asking.await;
            let _ = this.update(cx, |this, cx| {
                this.bulk.coming = None;
                match read {
                    Ok(now) => table.update(cx, |table, cx| {
                        ResultGrid::read_all_again(table, &rows, now, cx);
                        ResultGrid::came_back(table, side, next, cx);
                    }),
                    Err(error) => {
                        this.failed(DocumentsPage::Data, &error, cx);
                        this.stay_away(&table, cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn stay_away(&self, table: &Table, cx: &mut Context<Self>) {
        table.update(cx, |table, cx| {
            table.delegate_mut().stop_coming_back();
            cx.notify();
        });
    }

    fn not_read_again(&mut self, error: &Error, cx: &mut Context<Self>) {
        if connect::is_lost(error) {
            connect::close_readers(self.data.documents.take(), cx);
        }
    }

    fn is_stale(&mut self, cx: &mut Context<Self>) {
        if let Some(told) = &mut self.bulk.told {
            told.stale = true;
        }
        cx.notify();
    }
}

fn stopped() -> Error {
    Error::ConnectionLost {
        message: t!("connection.engine_stopped").into_owned(),
    }
}

/// `1 document`, `428,572 documents`.
pub fn documents(count_of: u64) -> String {
    match count_of {
        1 => t!("documents.one").into(),
        _ => t!("documents.count", documents = count(count_of as usize)).into(),
    }
}

/// Over the grid: how far the run is, or how the last one ended.
pub(super) fn lines(view: &DocumentsView, cx: &Context<MainWindow>) -> Vec<AnyElement> {
    let bar = view.bulk.under_way.as_ref().map(|it| bar(it, cx));
    let told = view.bulk.told.as_ref();
    let told = told.map(|told| told_line(view, told, cx));
    bar.into_iter().chain(told).collect()
}

/// In the place of the bar of the edits: there are none while it shows.
fn bar(under_way: &UnderWay, cx: &Context<MainWindow>) -> AnyElement {
    let tokens = tokens(cx);
    let text: SharedString = under_way.text().into();
    let BulkProgress { done, of, stopping } = under_way.progress();
    let in_parts = under_way.run.is_some() && under_way.job.way != BulkWay::Together;
    let far = (in_parts && !stopping).then(|| {
        let took: SharedString = time(under_way.work.since.elapsed()).into();
        h_flex()
            .flex_none()
            .gap(px(8.))
            .child(ui::progress::bar(done as f32 / of.max(1) as f32, cx))
            .child(took)
    });
    let cancel = small_button(
        "bulk-cancel",
        Some(IconName::Square),
        t!("toolbar.cancel").into(),
        cx,
    )
    .on_click(cx.listener(|this, _, _, cx| {
        if let Some(view) = this.active_documents().cloned() {
            view.update(cx, |view, cx| view.cancel_bulk(cx));
        }
    }));
    h_flex()
        .id("bulk-bar")
        .flex_none()
        .h(px(30.))
        .gap(px(8.))
        .pl(px(10.))
        .pr(px(8.))
        .bg(color(tokens.edit))
        .border_b_1()
        .border_color(color(tokens.line))
        .text_size(px(TEXT_SM))
        .text_color(color(tokens.fg))
        .whitespace_nowrap()
        .test_support()
        .aria_label(text.clone())
        .child(ui::spinner::waiting(text, cx))
        .children(far)
        .child(div().flex_1())
        .child(ui::button::off(cancel, under_way.work.cancelling))
        .into_any_element()
}

fn told_line(view: &DocumentsView, told: &Told, cx: &Context<MainWindow>) -> AnyElement {
    let button = |id: &'static str, label: std::borrow::Cow<'static, str>| {
        small_button(id, None, label.into(), cx)
    };
    let off = view.write_off(cx).is_some() || view.is_over();
    let stopped = match &told.what {
        What::End(Err(stopped)) => Some(stopped),
        _ => None,
    };
    let mut buttons = Vec::new();
    if told.tone() == Tone::Ok {
        let again = button("bulk-run-again", t!("result.run_again"));
        let again = again.on_click(cx.listener(|this, _, window, cx| {
            this.read_documents_again(window, cx);
        }));
        buttons.push(ui::button::off(again, view.outlives()));
    }
    if told.refused().is_some() {
        let show =
            button("bulk-show", t!("bulk.show_it")).on_click(cx.listener(|this, _, window, cx| {
                this.with_documents(window, cx, |view, window, cx| view.show_refused(window, cx))
            }));
        buttons.push(ui::button::off(show, view.is_over()));
    }
    if stopped.is_some_and(|stopped| stopped.can_continue) {
        let go_on = button("bulk-continue", t!("bulk.continue"))
            .on_click(cx.listener(|this, _, window, cx| this.continue_bulk(window, cx)));
        buttons.push(ui::button::off(go_on, off));
    }
    if stopped.is_some_and(|stopped| stopped.can_check()) {
        let check = button("bulk-check", t!("documents.check_again"))
            .on_click(cx.listener(|this, _, window, cx| this.check_bulk(window, cx)));
        buttons.push(ui::button::off(check, off));
    }
    if !told.is_done() {
        let close = button("bulk-close", t!("toast.close"));
        buttons.push(close.on_click(cx.listener(|this, _, _, cx| {
            if let Some(view) = this.active_documents().cloned() {
                view.update(cx, |view, cx| view.close_bulk(cx));
            }
        })));
    }
    let detail = told.stale.then(|| match told.job.verb {
        Verb::Update => t!("bulk.stale_update").into(),
        Verb::Delete => t!("bulk.stale_delete").into(),
    });
    let tone = told.tone();
    let icon = MessageIcon::of(tone);
    message_row("bulk-told", tone, icon, told.text(), detail, buttons, cx)
}

/// Why no cell can be edited meanwhile, at the end of the line under the grid.
pub(super) fn lock(view: &DocumentsView) -> Option<AnyElement> {
    let text: SharedString = match (&view.bulk.under_way, &view.bulk.reading) {
        (Some(under_way), _) => match under_way.job.verb {
            Verb::Update => t!("bulk.locked_update").into(),
            Verb::Delete => t!("bulk.locked_delete").into(),
        },
        (None, Some(_)) => t!("bulk.locked_reading").into(),
        (None, None) => return None,
    };
    let lock = h_flex()
        .id("edit-state")
        .flex_none()
        .gap(px(5.))
        .test_support()
        .aria_label(text.clone())
        .child(Icon::new(IconName::Lock).size(px(ICON_SM)).flex_none())
        .child(text);
    Some(lock.into_any_element())
}

/// The line under a grid that let go of documents: more of them come as it scrolls, up or down.
pub(super) fn cut_text(view: &DocumentsView, grid: &ResultGrid) -> String {
    let there = count(grid.database_rows());
    match grid.comes_back() && view.data.documents.is_some() {
        true => t!("documents.loaded_more", documents = there),
        false => t!("documents.closed", documents = there),
    }
    .into()
}
