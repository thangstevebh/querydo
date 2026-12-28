//! Update All… and Delete All… of a collection of documents: the change as in the database's shell,
//! then how many documents it is about, what it does to the first of them and the command, for the
//! user to agree to. Nothing goes to the server before Review…, and nothing is written before the
//! last button.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{
    Editor, EditorState, Enter, IndentInline, InputEvent, InputState, OutdentInline,
    TextDecorationCollection,
};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{
    BulkChange, BulkSample, BulkWork, ChangeProblem, DocumentNode, NodeClass, SampledAfter,
};
use qd_engine::{BulkError, BulkWay, Verb};
use qd_store::{Environment, SavedConnection};
use rust_i18n::t;

use crate::dialog::{self, Confirm, Dismiss};
use crate::documents_tab::{
    DocumentsView, Looked, Looking, RanFilter, SampledCell, documents_said,
};
use crate::environments;
use crate::filter_field::{FilterProblem, underline};
use crate::highlight;
use crate::result::count;
use crate::suggest::{self, Suggest};
use crate::theme::{self, ICON_SM, TEXT_SM, color, tokens};
use crate::ui::button::Look;
use crate::ui::{self, Size, Tone};
use crate::{RunStatement, shortcuts};

/// The text of a change that has none yet, and where its caret goes.
const BLANK: &str = "{$set: {}}";
const BLANK_CARET: usize = 8;
/// How long the typing stops before the app says what is wrong with the text.
const CHECK_AFTER: Duration = Duration::from_millis(700);
const COMPOSE_WIDTH: f32 = 600.;
const REVIEW_WIDTH: f32 = 620.;
const CHANGE_HEIGHT: f32 = 92.;
/// The columns of the documents that a delete shows.
const DELETED_COLUMNS: usize = 5;
/// An ObjectId whole: what tells two of them apart is at the end.
const ID_CHARS: f32 = 24.;
const CELL_PADDING: f32 = 8.;
const KEY_WIDTH: f32 = 116.;

#[derive(Clone)]
pub struct BulkAsk {
    /// The tab whose filter it goes by.
    pub view: Entity<DocumentsView>,
    pub saved: SavedConnection,
    pub deletes: bool,
    /// The environment of the connection, when that counts as production.
    pub production: Option<Environment>,
}

pub enum BulkDialogEvent {
    /// The run is under way, in the tab.
    Started,
    Closed,
}

enum Stage {
    Compose,
    /// The documents are being found; dropping it stops that.
    Finding {
        found: u64,
        _reading: Task<()>,
    },
    Review(Review),
    /// There is nothing to agree to, and why.
    Said(Tone, SharedString),
}

struct Review {
    looked: Looked,
    sample: Sample,
    /// The name to type first, and what is typed.
    name: Option<(SharedString, Entity<InputState>)>,
    /// Why it did not begin.
    refused: Option<SharedString>,
    _typing: Option<Subscription>,
}

/// The first documents, as the dialog draws them.
enum Sample {
    Update(Vec<SampleRow>),
    Delete(Vec<Vec<SampledCell>>),
}

#[derive(Debug, PartialEq)]
struct SampleRow {
    /// Of the first row of a document.
    id: Option<SharedString>,
    key: SharedString,
    now: Shown,
    after: Shown,
}

#[derive(Debug, PartialEq)]
enum Shown {
    Value(SharedString, NodeClass),
    /// What the app says in the place of a value.
    Said(SharedString),
    Refused(SharedString),
    Nothing,
}

impl Shown {
    fn of(node: Option<&DocumentNode>) -> Self {
        let Some(node) = node else {
            return Self::Said(t!("bulk.no_key").into());
        };
        let inside = node.inside.map(count);
        let text = match (node.class, inside) {
            (NodeClass::Text, _) => format!("'{}'", node.text),
            (NodeClass::Array, Some(inside)) => t!("bulk.array", count = inside).into(),
            (NodeClass::Object, Some(inside)) => t!("bulk.object", count = inside).into(),
            _ => node.text.clone(),
        };
        Self::Value(text.into(), node.class)
    }

    fn text(&self) -> SharedString {
        match self {
            Self::Value(text, _) | Self::Said(text) | Self::Refused(text) => text.clone(),
            Self::Nothing => SharedString::default(),
        }
    }
}

/// The change, as it is typed.
struct Compose {
    editor: Entity<EditorState>,
    suggest: Entity<Suggest>,
    read: Result<BulkChange, ChangeProblem>,
    problem: Option<SharedString>,
    mark: Option<TextDecorationCollection>,
    _checking: Option<Task<()>>,
    _edits: Subscription,
}

pub struct BulkDialog {
    ask: BulkAsk,
    /// `shop.orders`.
    name: SharedString,
    filter: RanFilter,
    /// `None` for a delete, which has nothing to type.
    compose: Option<Compose>,
    stage: Stage,
    focus: FocusHandle,
    scroll: ScrollHandle,
}

impl EventEmitter<BulkDialogEvent> for BulkDialog {}

impl BulkDialog {
    /// `None` when no documents are in the tab.
    pub fn open(ask: BulkAsk, window: &mut Window, cx: &mut App) -> Option<Entity<Self>> {
        let read = ask.view.read(cx);
        let filter = read.ran_filter(cx)?;
        let name = read.name().to_string().into();
        Some(cx.new(|cx| {
            let deletes = ask.deletes;
            let compose = (!deletes).then(|| Compose::new(&ask.view, window, cx));
            let mut dialog = Self {
                ask,
                name,
                filter,
                compose,
                stage: Stage::Compose,
                focus: cx.focus_handle(),
                scroll: ScrollHandle::new(),
            };
            match deletes {
                true => dialog.find(BulkWork::Delete, window, cx),
                false => dialog.compose(window, cx),
            }
            dialog
        }))
    }

    pub fn editor(&self) -> Option<&Entity<EditorState>> {
        self.compose.as_ref().map(|compose| &compose.editor)
    }

    pub fn suggest(&self) -> Option<&Entity<Suggest>> {
        self.compose.as_ref().map(|compose| &compose.suggest)
    }

    /// The field where the name is typed.
    pub fn name_field(&self) -> Option<&Entity<InputState>> {
        match &self.stage {
            Stage::Review(review) => review.name.as_ref().map(|(_, field)| field),
            _ => None,
        }
    }

    fn verb(&self) -> Verb {
        match self.ask.deletes {
            true => Verb::Delete,
            false => Verb::Update,
        }
    }

    /// Back too: the text is as it was.
    fn compose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Compose;
        if let Some(compose) = &self.compose {
            compose
                .editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
        cx.notify();
    }

    fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.stage, Stage::Compose) {
            return;
        }
        let Some(compose) = &mut self.compose else {
            return;
        };
        match compose.read.clone() {
            Ok(change) => self.find(BulkWork::Update(change), window, cx),
            Err(_) => {
                compose.say(cx);
                cx.notify();
            }
        }
    }

    fn find(&mut self, work: BulkWork, window: &mut Window, cx: &mut Context<Self>) {
        let production = self.ask.production.is_some();
        let saved = self.ask.saved.clone();
        let looking = self
            .ask
            .view
            .update(cx, |view, cx| view.look(work, production, &saved, cx));
        let reading = cx.spawn_in(window, async move |this, cx| {
            let Looking { look, documents } = match looking.await {
                Ok(looking) => looking,
                Err(why) => {
                    let _ =
                        this.update_in(cx, |this, window, cx| this.say(Tone::Err, why, window, cx));
                    return;
                }
            };
            let mut counted = look.found();
            let mut plan = std::pin::pin!(look.plan());
            let plan = loop {
                tokio::select! {
                    biased;
                    plan = &mut plan => break plan,
                    changed = counted.changed() => {
                        if changed.is_err() {
                            break plan.await;
                        }
                        let now = *counted.borrow_and_update();
                        let _ = this.update(cx, |this, cx| this.found(now, cx));
                    }
                }
            };
            let _ = this.update_in(cx, |this, window, cx| match plan {
                Ok(plan) => this.found_all(Looked { plan, documents }, window, cx),
                Err(error) => {
                    let tone = match error {
                        BulkError::NoneMatch { .. } => Tone::Info,
                        _ => Tone::Err,
                    };
                    this.say(tone, error.to_string().into(), window, cx);
                }
            });
        });
        self.stage = Stage::Finding {
            found: 0,
            _reading: reading,
        };
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn found(&mut self, now: u64, cx: &mut Context<Self>) {
        if let Stage::Finding { found, .. } = &mut self.stage {
            *found = now;
            cx.notify();
        }
    }

    fn found_all(&mut self, looked: Looked, window: &mut Window, cx: &mut Context<Self>) {
        let samples = looked.plan.samples();
        let view = self.ask.view.read(cx);
        let read = samples.iter().map(|sample| view.sampled(&sample.document));
        let sample = match self.verb() {
            Verb::Update => {
                let rows = samples.iter().zip(read);
                let rows = rows.flat_map(|(sample, cells)| update_rows(sample, &cells));
                Sample::Update(rows.collect())
            }
            Verb::Delete => Sample::Delete(deleted_cells(read.collect())),
        };
        let name = looked.plan.name_to_type().map(|name| {
            let field = cx.new(|cx| InputState::new(window, cx));
            (SharedString::from(name.to_owned()), field)
        });
        let typing = name.as_ref().map(|(_, field)| {
            field.update(cx, |field, cx| field.focus(window, cx));
            cx.subscribe(field, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
        });
        if name.is_none() {
            window.focus(&self.focus, cx);
        }
        self.scroll = ScrollHandle::new();
        self.stage = Stage::Review(Review {
            looked,
            sample,
            name,
            refused: None,
            _typing: typing,
        });
        cx.notify();
    }

    fn say(&mut self, tone: Tone, text: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Said(tone, text);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// The last button.
    fn run(&mut self, cx: &mut Context<Self>) {
        let Stage::Review(review) = &mut self.stage else {
            return;
        };
        if !review.is_agreed(cx) {
            return;
        }
        let typed = review.typed(cx);
        let (looked, saved) = (review.looked.clone(), self.ask.saved.clone());
        let began = self.ask.view.update(cx, |view, cx| {
            view.run_bulk(&looked, typed.as_deref(), &saved, cx)
        });
        match began {
            Ok(()) => cx.emit(BulkDialogEvent::Started),
            Err(why) => review.refused = Some(why),
        }
        cx.notify();
    }

    /// `Enter`. In the review it does nothing, not even in the field of the name: a run takes a
    /// click, or `Tab` and `Space`.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.stage {
            Stage::Compose => self.review(window, cx),
            Stage::Said(..) => cx.emit(BulkDialogEvent::Closed),
            Stage::Finding { .. } | Stage::Review(_) => {}
        }
    }

    /// `Esc` and Cancel. A text whose documents are being found is not lost with that.
    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.stage {
            Stage::Finding { .. } if self.compose.is_some() => self.compose(window, cx),
            _ => cx.emit(BulkDialogEvent::Closed),
        }
    }

    fn copy(&self, cx: &mut Context<Self>) {
        if let Stage::Review(review) = &self.stage {
            let command = review.looked.plan.command().to_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(command));
        }
    }
}

impl Compose {
    fn new(
        view: &Entity<DocumentsView>,
        window: &mut Window,
        cx: &mut Context<BulkDialog>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .scroll_beyond_last_line(Some(0))
                .cursor_surrounding_lines(Some(0))
                .language(highlight::DOCUMENT);
            editor.set_soft_wrap(true, window, cx);
            editor.set_highlighter_factory(highlight::factory(), cx);
            editor.set_value(BLANK, window, cx);
            editor.set_selected_range(BLANK_CARET..BLANK_CARET, cx);
            editor
        });
        let keys = view.update(cx, |_, cx| DocumentsView::change_keys(cx));
        let suggest = cx.new(|cx| Suggest::of_documents(editor.clone(), keys, cx));
        let edits = cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.edited(cx);
            }
        });
        Self {
            read: view.read(cx).read_change(BLANK),
            editor,
            suggest,
            problem: None,
            mark: None,
            _checking: None,
            _edits: edits,
        }
    }

    /// Says what is wrong with the text, unless nothing is typed yet.
    fn say(&mut self, cx: &mut App) {
        let wrong = self.read.as_ref().err().filter(|problem| !problem.empty);
        let wrong = wrong.map(|it| FilterProblem::new(it.said.clone(), vec![it.at.clone()]));
        underline(&mut self.mark, &self.editor, wrong.as_ref(), cx);
        self.problem = wrong.map(|problem| problem.text);
    }
}

/// The text.
impl BulkDialog {
    fn edited(&mut self, cx: &mut Context<Self>) {
        let Some(compose) = &mut self.compose else {
            return;
        };
        let text = compose.editor.read(cx).value();
        compose.read = self.ask.view.read(cx).read_change(&text);
        compose.problem = None;
        underline(&mut compose.mark, &compose.editor, None, cx);
        compose._checking = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CHECK_AFTER).await;
                let waits = this.update(cx, |this, cx| {
                    let Some(compose) = &mut this.compose else {
                        return false;
                    };
                    // A word half typed is being chosen from the menu.
                    if compose.suggest.read(cx).is_open() {
                        return true;
                    }
                    compose.say(cx);
                    cx.notify();
                    false
                });
                if !matches!(waits, Ok(true)) {
                    return;
                }
            }
        }));
        cx.notify();
    }
}

impl Review {
    fn typed(&self, cx: &App) -> Option<String> {
        let (_, field) = self.name.as_ref()?;
        Some(field.read(cx).value().to_string())
    }

    /// The name is typed, letter by letter, where one has to be.
    fn is_agreed(&self, cx: &App) -> bool {
        let typed = self.typed(cx);
        self.looked.plan.name_to_type() == typed.as_deref()
    }
}

/// The first of the columns that some of these documents have.
fn deleted_cells(documents: Vec<Vec<SampledCell>>) -> Vec<Vec<SampledCell>> {
    let there = |col: usize| {
        let mut cells = documents.iter().filter_map(|cells| cells.get(col));
        cells.any(|cell| cell.text.is_some())
    };
    let columns = documents.first().map_or(0, Vec::len);
    let shown: Vec<bool> = (0..columns).map(there).collect();
    let cells = documents.into_iter().map(|cells| {
        let cells = cells.into_iter().zip(&shown);
        let cells = cells.filter_map(|(cell, shown)| shown.then_some(cell));
        cells.take(DELETED_COLUMNS).collect()
    });
    cells.collect()
}

/// The rows of one document: a key each.
fn update_rows(sample: &BulkSample, cells: &[SampledCell]) -> Vec<SampleRow> {
    let id = cells.iter().find(|cell| cell.name == "_id");
    let id = id.and_then(|cell| cell.text.clone()).unwrap_or_default();
    let mut id = Some(SharedString::from(id));
    let mut rows: Vec<SampleRow> = Vec::new();
    for key in &sample.keys {
        let after = match &key.after {
            SampledAfter::Is(node) => Shown::of(node.as_ref()),
            SampledAfter::Refused { here, .. } => {
                Shown::Refused(t!("bulk.refused", why = here).into())
            }
            SampledAfter::NotShown => Shown::Said(t!("bulk.not_shown").into()),
        };
        rows.push(SampleRow {
            id: id.take(),
            key: key.path.clone().into(),
            now: Shown::of(key.before.as_ref()),
            after,
        });
    }
    let more = match sample.more {
        0 => None,
        1 => Some(t!("bulk.more_keys_one")),
        more => Some(t!("bulk.more_keys", count = count(more))),
    };
    let alone = match &sample.refused {
        Some(_) => Some(Shown::Refused(t!("bulk.refused_whole").into())),
        None if rows.is_empty() => Some(Shown::Said(t!("bulk.unchanged").into())),
        None => None,
    };
    let said = more.map(|more| (more.into(), Shown::Nothing));
    for (key, after) in said
        .into_iter()
        .chain(alone.map(|alone| (SharedString::default(), alone)))
    {
        rows.push(SampleRow {
            id: id.take(),
            key,
            now: Shown::Nothing,
            after,
        });
    }
    rows
}

impl Render for BulkDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (icon, width) = match (self.ask.deletes, &self.stage) {
            (true, _) => (IconName::Trash, REVIEW_WIDTH),
            (false, Stage::Review(_)) => (IconName::Pencil, REVIEW_WIDTH),
            (false, _) => (IconName::Pencil, COMPOSE_WIDTH),
        };
        let (title, place) = match &self.stage {
            Stage::Review(review) => (self.review_title(review), self.review_place(review)),
            _ => (self.plain_title(), self.place()),
        };
        let title: SharedString = title.into();
        let badge = self.ask.production.as_ref().map(|environment| {
            let Environment { label, color, .. } = environment;
            (label.clone().into(), environments::badge(label, *color, cx))
        });
        let body = match &self.stage {
            Stage::Compose => self.compose_body(window, cx),
            Stage::Finding { found, .. } => finding(*found, cx),
            Stage::Review(review) => self.review_body(review, cx),
            Stage::Said(tone, text) => {
                let said = ui::message::plain("bulk-said", *tone, text.clone(), cx);
                dialog::body().child(said)
            }
        };
        dialog::panel("bulk-dialog", width, cx)
            .max_h(dialog::max_height(window, cx))
            .key_context(dialog::CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            // The editor would take the key for itself.
            .capture_action(cx.listener(|this, key: &Enter, window, cx| {
                if key.secondary {
                    this.review(window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &RunStatement, window, cx| this.review(window, cx)))
            .test_support()
            .aria_label(title.clone())
            .child(
                dialog::title(icon, None, title.clone())
                    .id("bulk-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(dialog::explanation_with("bulk-place", &place, badge, cx))
            .child(body)
            .child(self.footer(cx))
            .focus_trap("bulk-dialog", &self.focus)
    }
}

fn finding(found: u64, cx: &App) -> Div {
    let text: SharedString = match found {
        0 => t!("bulk.finding").into(),
        found => t!("bulk.finding_so_far", documents = count(found as usize)).into(),
    };
    let line = ui::spinner::waiting(text.clone(), cx);
    dialog::body().child(line.id("bulk-finding").test_support().aria_label(text))
}

/// What the dialog says.
impl BulkDialog {
    fn place(&self) -> String {
        t!("bulk.place", place = self.ask.saved.name).into()
    }

    fn plain_title(&self) -> String {
        match self.verb() {
            Verb::Update => t!("bulk.update_in", name = self.name).into(),
            Verb::Delete => t!("bulk.delete_from", name = self.name).into(),
        }
    }

    fn review_title(&self, review: &Review) -> String {
        let all = review.looked.plan.count() as u64;
        let (documents, name) = (documents_said(all), &self.name);
        match (self.verb(), self.filter.filters) {
            (Verb::Update, true) => t!("bulk.update_these", documents = documents, name = name),
            (Verb::Delete, true) => t!("bulk.delete_these", documents = documents, name = name),
            (Verb::Update, false) if all == 1 => t!("bulk.update_every_one", name = name),
            (Verb::Delete, false) if all == 1 => t!("bulk.delete_every_one", name = name),
            (Verb::Update, false) => t!("bulk.update_every", documents = documents, name = name),
            (Verb::Delete, false) => t!("bulk.delete_every", documents = documents, name = name),
        }
        .into()
    }

    /// Where, and how it is written there: what a run that stops leaves depends on that.
    fn review_place(&self, review: &Review) -> String {
        let on = self.place();
        let plan = &review.looked.plan;
        if plan.count() == 1 {
            return on;
        }
        match (plan.way(), self.verb()) {
            (BulkWay::Together, Verb::Update) => t!("bulk.updates_together", on = on),
            (BulkWay::Together, Verb::Delete) => t!("bulk.deletes_together", on = on),
            (BulkWay::Groups, Verb::Update) => t!("bulk.updates_groups", on = on),
            (BulkWay::Groups, Verb::Delete) => t!("bulk.deletes_groups", on = on),
            (BulkWay::Each, _) => t!("bulk.in_turn", on = on),
        }
        .into()
    }

    fn compose_body(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let Some(compose) = &self.compose else {
            return dialog::body();
        };
        let tokens = tokens(cx);
        let filter = match self.filter.filters {
            true => ui::field::with_named_hint(
                dialog::commands("bulk-filter", self.filter.text.clone(), cx),
                "bulk-filter-hint",
                t!("bulk.filter_hint").into(),
                cx,
            ),
            false => {
                let text: SharedString = t!("bulk.every_updated").into();
                let line = div().id("bulk-filter").test_support();
                let line = line.aria_label(text.clone()).py(px(5.)).child(text);
                v_flex().child(line)
            }
        };
        let other = self.filter.other_typed.then(|| {
            let text = t!("bulk.other_typed").into();
            ui::message::plain("bulk-other-typed", Tone::Info, text, cx)
        });
        let wrong = compose.problem.is_some();
        let focused = compose.editor.focus_handle(cx).is_focused(window);
        let border = match (wrong, focused) {
            (true, _) => tokens.err,
            (false, true) => tokens.accent,
            (false, false) => tokens.edge,
        };
        let editor = suggest::keys(div().id("bulk-change"), &compose.suggest)
            .test_support()
            .aria_label(t!("bulk.change"))
            .h(px(CHANGE_HEIGHT))
            .border_1()
            .border_color(color(border))
            .bg(color(tokens.bg))
            .font_family(theme::code_font(cx))
            .text_size(px(theme::code_text_sm(cx)))
            // The keys of a form: a change has no use for tabs.
            .capture_action(|_: &IndentInline, window, cx| {
                window.focus_next(cx);
                cx.stop_propagation();
            })
            .capture_action(|_: &OutdentInline, window, cx| {
                window.focus_prev(cx);
                cx.stop_propagation();
            })
            .child(Editor::new(&compose.editor).appearance(false).size_full())
            .children(suggest::menu(&compose.suggest, "", None, window, cx));
        let under = match &compose.problem {
            Some(problem) => problem_line("bulk-problem", problem.clone(), cx),
            None => ui::field::hint(t!("bulk.change_hint"), cx).into_any_element(),
        };
        let fields = v_flex()
            .gap(px(10.))
            .child(ui::field::field(
                t!("bulk.filter"),
                filter.gap(px(6.)).children(other),
                cx,
            ))
            .child(ui::field::field(
                t!("bulk.change"),
                v_flex().child(editor).child(under),
                cx,
            ));
        let fields = dialog::scrolling("bulk-compose", &self.scroll, fields);
        dialog::body().min_h_0().child(fields)
    }

    fn review_body(&self, review: &Review, cx: &mut Context<Self>) -> Div {
        let plan = &review.looked.plan;
        let warned = |id, text: String| ui::message::plain(id, Tone::Warn, text.into(), cx);
        let refused = plan.refused_samples();
        let refused = refused.map(|text| warned("bulk-refused", text));
        let every = (!self.filter.filters).then(|| {
            let text = match self.verb() {
                Verb::Update => t!("bulk.every_updated"),
                Verb::Delete => t!("bulk.every_deleted"),
            };
            warned("bulk-every", text.into())
        });
        let production = self.ask.production.as_ref().map(|environment| {
            let text = t!("bulk.production", environment = environment.name);
            warned("bulk-production", text.into())
        });
        let alone = plan.way() == BulkWay::Each && plan.count() > 1;
        let alone = alone.then(|| {
            let text = match (self.verb(), plan.is_capped()) {
                (Verb::Update, false) => t!("bulk.no_transactions_update"),
                (Verb::Delete, false) => t!("bulk.no_transactions_delete"),
                (Verb::Update, true) => t!("bulk.capped_update"),
                (Verb::Delete, true) => t!("bulk.capped_delete"),
            };
            warned("bulk-no-transactions", text.into())
        });
        let command = plan.command().to_owned();
        let read = v_flex()
            .gap(px(10.))
            .child(dialog::whole_commands("bulk-command", command.into(), cx))
            // Nothing is left to know of documents that all go.
            .when(self.filter.filters || !self.ask.deletes, |this| {
                this.child(review.sample_box(cx))
            });
        let name = review.name.as_ref().map(|(name, field)| {
            let label = t!("bulk.type_name", name = name);
            h_flex()
                .flex_none()
                .gap(px(10.))
                .child(dialog::marked("bulk-type-name", &label, cx))
                .child(
                    ui::input::input(field, "bulk-name", Size::Regular)
                        .font_family(theme::code_font(cx))
                        .flex_1(),
                )
        });
        let error = review.refused.clone();
        let error = error.map(|text| ui::message::plain("bulk-error", Tone::Err, text, cx));
        let kept = [refused, every, production, alone];
        dialog::body()
            .min_h_0()
            .child(dialog::scrolling("bulk-review", &self.scroll, read))
            .children(kept.into_iter().flatten())
            .children(name)
            .children(error)
    }

    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let button = |id, icon, label: std::borrow::Cow<'static, str>, look| {
            ui::button::button(id, icon, label, look, cx)
        };
        let cancel = |look| {
            button("bulk-cancel", None, t!("dialog.cancel"), look)
                .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx)))
        };
        let back = self.compose.as_ref().map(|_| {
            button("bulk-back", None, t!("bulk.back"), Look::Plain)
                .on_click(cx.listener(|this, _, window, cx| this.compose(window, cx)))
        });
        let footer = dialog::footer(cx);
        match &self.stage {
            Stage::Compose => {
                let ready = self.compose.as_ref().is_some_and(|it| it.read.is_ok());
                let review = button("bulk-review-button", None, t!("bulk.review"), Look::Primary);
                let review = review
                    .child(ui::label::kbd(shortcuts::label("cmd-enter")))
                    .on_click(cx.listener(|this, _, window, cx| this.review(window, cx)));
                footer
                    .child(div().flex_1())
                    .child(cancel(Look::Plain))
                    .child(ui::button::off(review, !ready))
            }
            Stage::Finding { .. } => footer.child(div().flex_1()).child(cancel(Look::Plain)),
            Stage::Said(..) => {
                let close = button("bulk-dialog-close", None, t!("bulk.close"), Look::Primary)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(BulkDialogEvent::Closed)));
                footer.child(div().flex_1()).children(back).child(close)
            }
            Stage::Review(review) => {
                let copy = button(
                    "bulk-copy",
                    Some(IconName::Copy),
                    t!("result.copy"),
                    Look::Plain,
                )
                .on_click(cx.listener(|this, _, _, cx| this.copy(cx)));
                let look = match self.ask.deletes || self.ask.production.is_some() {
                    true => Look::Danger,
                    false => Look::Primary,
                };
                let run = button("bulk-run", None, self.run_label(review).into(), look)
                    .on_click(cx.listener(|this, _, _, cx| this.run(cx)));
                footer
                    .child(copy)
                    .child(div().flex_1())
                    .children(back)
                    .child(cancel(Look::Plain))
                    .child(ui::button::off(run, !review.is_agreed(cx)))
            }
        }
    }

    fn run_label(&self, review: &Review) -> String {
        if let Some(Environment { name, .. }) = &self.ask.production {
            return match self.verb() {
                Verb::Update => t!("bulk.update_in_production", environment = name).into(),
                Verb::Delete => t!("bulk.delete_in_production", environment = name).into(),
            };
        }
        let all = review.looked.plan.count();
        match (self.verb(), all) {
            (Verb::Update, 1) => t!("bulk.update_one_button").into(),
            (Verb::Delete, 1) => t!("bulk.delete_one_button").into(),
            (Verb::Update, _) => t!("bulk.update_button", count = count(all)).into(),
            (Verb::Delete, _) => t!("bulk.delete_button", count = count(all)).into(),
        }
    }
}

pub(crate) fn problem_line(id: &'static str, text: SharedString, cx: &App) -> AnyElement {
    let err = color(tokens(cx).err);
    h_flex()
        .id(id)
        .test_support()
        .aria_label(text.clone())
        .items_start()
        .gap(px(6.))
        .mt(px(4.))
        .text_size(px(TEXT_SM))
        .line_height(relative(1.45))
        .text_color(err)
        .child(
            Icon::new(IconName::CircleX)
                .size(px(ICON_SM))
                .flex_none()
                .mt(px(2.)),
        )
        .child(div().flex_1().min_w_0().child(text))
        .into_any_element()
}

/// The first documents.
impl Review {
    fn sample_box(&self, cx: &App) -> Div {
        let tokens = tokens(cx);
        let (all, shown) = (self.looked.plan.count(), self.looked.plan.samples().len());
        let title: SharedString = match (all, shown) {
            (1, _) => t!("bulk.the_one").into(),
            (all, shown) if all == shown => {
                t!("bulk.all_of", documents = documents_said(all as u64)).into()
            }
            _ => t!("bulk.first", documents = documents_said(shown as u64)).into(),
        };
        let table = v_flex()
            .border_1()
            .border_color(color(tokens.line))
            .bg(color(tokens.bg))
            .text_size(px(theme::code_text_sm(cx)));
        let table = match &self.sample {
            Sample::Update(rows) => {
                let head = [
                    ("_id".into(), Some(id_width(cx))),
                    (t!("bulk.key").into(), Some(KEY_WIDTH)),
                    (t!("bulk.now").into(), None),
                    (t!("bulk.after").into(), None),
                ];
                let head: [(SharedString, Option<f32>); 4] = head;
                let head = head.map(|(name, width)| cell(width).child(name));
                let rows = rows.iter().enumerate();
                table
                    .child(head_row(cx).children(head))
                    .children(rows.map(|(ix, row)| row.draw(ix, cx)))
            }
            Sample::Delete(documents) => {
                let names = documents.first().into_iter().flatten();
                let head = names.map(|it| {
                    let name = cell(it.width(cx)).child(SharedString::from(it.name.clone()));
                    name.when(it.number, |name| name.text_right())
                });
                let rows = documents.iter().enumerate();
                table
                    .child(head_row(cx).children(head))
                    .children(rows.map(|(ix, cells)| deleted_row(ix, cells, cx)))
            }
        };
        v_flex()
            .gap(px(6.))
            .child(
                div()
                    .id("bulk-sample-title")
                    .test_support()
                    .aria_label(title.clone())
                    .text_size(px(TEXT_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color(tokens.fg2))
                    .child(title),
            )
            .child(table)
    }
}

/// The code fonts are at most 0.62 of their size wide.
fn id_width(cx: &App) -> f32 {
    ID_CHARS * 0.62 * theme::code_text_sm(cx) + 2. * CELL_PADDING
}

/// `None` for one that takes its share of what is left.
fn cell(width: Option<f32>) -> Div {
    let cell = div().px(px(CELL_PADDING)).truncate();
    match width {
        Some(width) => cell.w(px(width)).flex_none(),
        None => cell.flex_1().min_w_0(),
    }
}

fn head_row(cx: &App) -> Div {
    let tokens = tokens(cx);
    h_flex()
        .h(px(24.))
        .bg(color(tokens.panel))
        .text_size(px(TEXT_SM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color(tokens.fg2))
}

fn sample_row(
    ix: usize,
    starts: bool,
    label: String,
    cx: &App,
) -> impl IntoElement + ParentElement + use<> {
    let tokens = tokens(cx);
    h_flex()
        .id(("bulk-sample", ix))
        .test_support()
        .aria_label(label)
        .h(px(24.))
        .border_t_1()
        .border_color(color(if starts { tokens.line } else { tokens.grid }))
        .font_family(theme::code_font(cx))
}

impl SampleRow {
    fn draw(&self, ix: usize, cx: &App) -> impl IntoElement + use<> {
        let id = self.id.clone().unwrap_or_default();
        let (now, after) = (self.now.text(), self.after.text());
        let label = [&id, &self.key, &now, &after].map(|text| text.to_string());
        let label: Vec<String> = label.into_iter().filter(|text| !text.is_empty()).collect();
        sample_row(ix, self.id.is_some(), label.join(" · "), cx)
            .child(cell(Some(id_width(cx))).child(id))
            .child(cell(Some(KEY_WIDTH)).child(self.key.clone()))
            .child(self.now.draw(cx))
            .child(self.after.draw(cx))
    }
}

impl Shown {
    fn draw(&self, cx: &App) -> Div {
        let tokens = tokens(cx);
        let ink = match self {
            Self::Value(_, NodeClass::Text) => tokens.str,
            Self::Value(..) => tokens.fg,
            Self::Said(_) | Self::Nothing => tokens.fg2,
            Self::Refused(_) => tokens.err,
        };
        let said = matches!(self, Self::Said(_));
        cell(None)
            .text_color(color(ink))
            .when(said, |cell| cell.italic())
            .child(self.text())
    }
}

fn deleted_row(ix: usize, cells: &[SampledCell], cx: &App) -> impl IntoElement + use<> {
    let tokens = tokens(cx);
    let text = |it: &SampledCell| it.text.clone().unwrap_or_else(|| "—".to_owned());
    let label: Vec<String> = cells.iter().map(text).collect();
    let cells = cells.iter().map(|it| {
        let missing = it.text.is_none();
        cell(it.width(cx))
            .when(it.number, |cell| cell.text_right())
            .when(missing, |cell| cell.text_color(color(tokens.fg2)))
            .child(text(it))
    });
    sample_row(ix, true, label.join(" · "), cx).children(cells)
}

impl SampledCell {
    fn width(&self, cx: &App) -> Option<f32> {
        (self.name == "_id").then(|| id_width(cx))
    }
}
