//! The filter of a collection of documents. The text of the FILTER field is the only place it is
//! kept: Filter… of a column writes there, and so does what puts a filter right that finds nothing.
//! Text the driver cannot read is marked and not sent.

use std::cell::OnceCell;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::h_flex;
use gpui_kit::component::input::{InputEvent, Undo};
use gpui_kit::*;
use qd_core::{
    Database, DocumentColumn, DocumentComparison, DocumentRead, Error, MistakenKey, TextProblem,
    TextProblemKind,
};
use qd_engine::{DocumentTexts, RunState};
use qd_store::{DocumentSort, DocumentsPage};
use rust_i18n::t;

use super::{Changed, DocumentsView, Sent, sort};
use crate::bridge::EngineBridge;
use crate::document_filter_box::{DocumentBoxEvent, DocumentFilterBox, Setup};
use crate::filter_field::{FilterProblem, FilterText, Layout};
use crate::grid::ResultGrid;
use crate::reading::Work;
use crate::suggest::{DocumentKeys, DocumentKeysNow, DocumentPart, Suggest};
use crate::table_tab::{self, BarField, FieldLook};
use crate::theme::{TEXT_SM, color, tokens};
use crate::window::MainWindow;
use crate::{highlight, json_layout, ui};

/// How long the typing stops before the text is read: while a word is typed, most of it is wrong.
pub(super) const CHECK_AFTER: Duration = Duration::from_millis(700);

/// The driver's words, once the database of the tab's connection is known.
type Texts = Rc<OnceCell<DocumentTexts>>;

pub(super) struct FilterState {
    texts: Texts,
    pub field: FilterText,
    /// The keys of every read of the tab, the kind of each as last seen: a filter that finds
    /// nothing is put right with the keys seen before it.
    keys: Vec<DocumentColumn>,
    pub box_open: Option<OpenBox>,
    /// The documents the filter of the grid keeps, once counted.
    pub count: Option<u64>,
    pub counting: Option<Work>,
    replaced: Option<Replaced>,
    _checking: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// The text the app wrote over the one of the FILTER field, until `⌘Z` takes it back. The field
/// forgets its own edits each time it opens as a box, so it cannot.
struct Replaced {
    /// What the app wrote, on one line.
    line: String,
    before: String,
    /// The sort before, when the app changed it with the text and the user has not since.
    order: Option<Vec<DocumentSort>>,
}

pub(super) struct OpenBox {
    _entity: Entity<DocumentFilterBox>,
    _events: Subscription,
}

struct DocumentLayout(Texts);

impl Layout for DocumentLayout {
    fn lines(&self, text: &str) -> Option<String> {
        self.0.get()?.lay_out(text, true).map(|laid| laid.text)
    }

    fn line(&self, text: &str) -> Option<String> {
        let laid = self.0.get().and_then(|texts| texts.lay_out(text, false));
        if let Some(laid) = laid {
            return Some(laid.text);
        }
        // On one line, a comment to the end of its line would take in what comes after it.
        if text.contains("//") {
            return None;
        }
        match table_tab::one_line(text) {
            std::borrow::Cow::Owned(line) => Some(line),
            std::borrow::Cow::Borrowed(_) => None,
        }
    }

    fn caret(&self, text: &str) -> Option<(Range<usize>, usize)> {
        let laid = self.0.get()?.lay_out(text, true)?;
        let at = json_layout::caret_in(&laid.text, &laid.object);
        (laid.text == text).then_some((laid.object, at))
    }
}

/// What the text of `part` is suggested, each time it is asked.
pub(super) fn known_keys(part: DocumentPart, cx: &mut Context<DocumentsView>) -> DocumentKeysNow {
    let view = cx.entity().downgrade();
    Rc::new(move |cx| view.upgrade()?.read(cx).filter.known(part))
}

impl FilterState {
    pub fn new(text: &str, window: &mut Window, cx: &mut Context<DocumentsView>) -> Self {
        let texts = Texts::default();
        let keys = known_keys(DocumentPart::Filter, cx);
        let field = FilterText::new(
            text.to_owned(),
            highlight::DOCUMENT,
            Rc::new(DocumentLayout(Rc::clone(&texts))),
            |editor, cx| cx.new(|cx| Suggest::of_documents(editor, keys, cx)),
            window,
            cx,
        );
        let focus = field.editor.focus_handle(cx);
        let subscriptions = vec![
            cx.subscribe(&field.editor, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.filter_edited(cx);
                }
            }),
            cx.on_focus_in(&focus, window, |this, window, cx| {
                this.set_expanded(true, false, window, cx);
            }),
            cx.on_focus_out(&focus, window, |this, _, window, cx| {
                this.set_expanded(false, false, window, cx);
            }),
        ];
        Self {
            texts,
            field,
            keys: Vec::new(),
            box_open: None,
            count: None,
            counting: None,
            replaced: None,
            _checking: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn texts(&self) -> Option<&DocumentTexts> {
        self.texts.get()
    }

    fn known(&self, part: DocumentPart) -> Option<DocumentKeys> {
        let noted = self.keys.iter().map(|key| {
            let kind = &key.type_name;
            let note = match (key.indexed, kind.is_empty()) {
                (true, true) => t!("documents.index").into_owned(),
                (true, false) => t!("documents.indexed", kind = kind).into_owned(),
                (false, _) => kind.clone(),
            };
            (key.clone(), note)
        });
        Some(DocumentKeys {
            part,
            texts: self.texts.get()?.clone(),
            keys: noted.collect(),
            read: !self.keys.is_empty(),
        })
    }

    pub fn keys(&self) -> &[DocumentColumn] {
        &self.keys
    }

    /// The keys of a read. One that only an index names keeps the kind it was seen with.
    pub fn keep_keys(&mut self, came: Vec<DocumentColumn>) {
        for key in came {
            match self.keys.iter_mut().find(|known| known.path == key.path) {
                Some(known) if key.type_name.is_empty() => known.indexed = key.indexed,
                Some(known) => *known = key,
                None => self.keys.push(key),
            }
        }
    }

    /// What the filter `text` compares with text by mistake, by the kinds of the keys seen.
    fn mistaken(&self, text: &str) -> Option<MistakenKey> {
        self.texts.get()?.mistaken_key(text, &self.keys)
    }
}

/// The FILTER field.
impl DocumentsView {
    pub fn filter_text(&self) -> &FilterText {
        &self.filter.field
    }

    /// The database of the tab's connection, once the connections are listed.
    pub fn set_database(&mut self, database: Database, cx: &mut Context<Self>) {
        if self.filter.texts.get().is_some() {
            return;
        }
        let texts = cx
            .global::<EngineBridge>()
            .engine()
            .document_texts(database);
        if let Some(texts) = texts {
            let _ = self.filter.texts.set(texts);
            self.check_filter(cx);
            self.read_stages(cx);
            self.check_stages(cx);
        }
    }

    pub fn set_expanded(
        &mut self,
        open: bool,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter.field.set_expanded(open, focus, window, cx);
        cx.notify();
    }

    pub fn leave_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let grid = self.data.shown.as_ref();
        let grid = grid.map(|shown| shown.table.read(cx).focus_handle(cx));
        self.filter.field.leave(grid, window, cx);
        cx.notify();
    }

    fn filter_edited(&mut self, cx: &mut Context<Self>) {
        self.set_filter_problem(None, cx);
        self.keep_filter(cx);
        self.filter._checking = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CHECK_AFTER).await;
                let waits = this.update(cx, |this, cx| {
                    // A key half typed is being chosen from the menu.
                    let choosing = this.filter.field.suggest.read(cx).is_open();
                    if !choosing {
                        this.check_filter(cx);
                    }
                    choosing
                });
                if !matches!(waits, Ok(true)) {
                    return;
                }
            }
        }));
    }

    /// Marks what cannot be read of the text; nothing is sent.
    fn check_filter(&mut self, cx: &mut Context<Self>) {
        let text = self.filter.field.text(cx);
        let read = self.filter.texts().map(|texts| texts.read_filter(&text));
        if let Some(Err(problem)) = read {
            self.set_filter_problem(Some(text_problem(&problem, false)), cx);
        }
    }

    pub(super) fn set_filter_problem(
        &mut self,
        problem: Option<FilterProblem>,
        cx: &mut Context<Self>,
    ) {
        self.filter.field.set_problem(problem, cx);
        cx.notify();
    }

    pub(super) fn one_line(&self, text: String) -> String {
        let layout = DocumentLayout(Rc::clone(&self.filter.texts));
        layout.line(&text).unwrap_or(text)
    }

    /// The filter as `workspace.json` keeps it, on one line.
    fn keep_filter(&mut self, cx: &mut Context<Self>) {
        let line = self.one_line(self.filter.field.text(cx));
        let filter = line.trim().to_owned();
        if self.record.filter != filter {
            self.record.filter = filter;
            cx.emit(Changed);
        }
    }

    /// The filter to send with the sort, or what is wrong with its text, which then stays unsent.
    pub(super) fn read_filter(&mut self, cx: &mut Context<Self>) -> Option<Sent> {
        self.filter._checking = None;
        let text = self.filter.field.text(cx);
        let read = self.filter.texts().map(|texts| texts.read_filter(&text));
        let filter = match read {
            Some(Err(problem)) => {
                self.set_filter_problem(Some(text_problem(&problem, true)), cx);
                return None;
            }
            // Without a driver for the database no connection opens either.
            None => None,
            Some(Ok(filter)) => {
                self.set_filter_problem(None, cx);
                filter
            }
        };
        Some(Sent {
            text,
            filter,
            order: self.record.order.clone(),
            unindexed: None,
            ran: None,
        })
    }

    /// The server's words when `error` is about the filter it was sent.
    pub(super) fn filter_refused(
        &mut self,
        error: &Error,
        sent: &Sent,
        cx: &mut Context<Self>,
    ) -> Option<SharedString> {
        let refused = self.filter.texts().filter(|_| sent.filter.is_some());
        let reason = refused?.refused(error)?;
        let server = self.data.documents.as_ref();
        let database = server.map_or("", |documents| &documents.server().product);
        let text = t!("point_filter.refused", database = database, reason = reason);
        let mut problem = FilterProblem::new(text, Vec::new());
        problem.word = operator_named(reason);
        let text = problem.text.clone();
        self.set_filter_problem(Some(problem), cx);
        Some(text)
    }

    /// A filter the app wrote takes the place of the text, and the documents are read again.
    pub(super) fn put_filter(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.write_filter(text, window, cx);
        self.read_again(cx);
    }

    pub(super) fn write_filter(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = match self.filter.field.expanded {
            true => text,
            false => self.one_line(text),
        };
        self.filter.field.set_text(text, window, cx);
        self.set_filter_problem(None, cx);
        self.keep_filter(cx);
    }

    /// As [`Self::write_filter`], and `⌘Z` brings back the text there was; with `order` for the
    /// sort, that too.
    pub(super) fn replace_filter(
        &mut self,
        text: String,
        order: Option<Vec<DocumentSort>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = self.filter.field.text(cx);
        self.write_filter(text, window, cx);
        let line = self.one_line(self.filter.field.text(cx));
        let sorted = order.filter(|order| *order != self.record.order);
        if sorted.is_none() && self.one_line(before.clone()) == line {
            return;
        }
        self.filter.replaced = Some(Replaced {
            line,
            before,
            order: sorted.map(|order| std::mem::replace(&mut self.record.order, order)),
        });
    }

    /// `⌘Z` in the FILTER field, on a text the app wrote there.
    pub fn undo_replaced(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let line = self.one_line(self.filter.field.text(cx));
        let replaced = self.filter.replaced.take_if(|it| it.line == line);
        let Some(replaced) = replaced else {
            return false;
        };
        if let Some(order) = replaced.order {
            self.record.order = order;
            cx.emit(Changed);
        }
        self.write_filter(replaced.before, window, cx);
        true
    }

    /// The user sorted: `⌘Z` in the field leaves that alone.
    pub(super) fn keep_sort(&mut self) {
        if let Some(replaced) = &mut self.filter.replaced {
            replaced.order = None;
        }
    }

    pub fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.put_filter(String::new(), window, cx);
    }

    /// Use ObjectId: the text the filter compares with ids becomes ids.
    pub fn fix_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sent = self
            .data
            .shown
            .as_ref()
            .map(|shown| shown.sent.text.clone());
        // The text may have been edited since it was sent.
        let texts = [Some(self.filter.field.text(cx)), sent];
        let fixed = texts
            .iter()
            .flatten()
            .find_map(|text| self.filter.mistaken(text)?.fixed);
        if let Some(fixed) = fixed {
            self.put_filter(fixed, window, cx);
        }
    }

    /// Nothing matched the filter sent: what it compares with text by mistake, when that is why.
    pub fn no_match(&self, cx: &App) -> Option<Option<MistakenKey>> {
        let shown = self.data.shown.as_ref()?;
        let rows = shown.table.read(cx).delegate().row_count();
        let none = shown.status.loaded == 0 && rows == 0 && shown.status.state == RunState::Done;
        (none && shown.sent.filter.is_some()).then(|| self.filter.mistaken(&shown.sent.text))
    }
}

/// Filter… of a column.
impl DocumentsView {
    /// The columns the filter `text` has a condition on, for the marks in their heads.
    pub(super) fn filtered(&self, text: &str, columns: &[DocumentColumn]) -> Vec<usize> {
        let Some(texts) = self.filter.texts() else {
            return Vec::new();
        };
        let columns = columns.iter().enumerate();
        columns
            .filter(|(_, column)| texts.read_condition(text, column).is_some())
            .map(|(at, _)| at)
            .collect()
    }

    /// The columns no filter can name.
    pub(super) fn unnamed(&self, columns: &[DocumentColumn]) -> Vec<usize> {
        let Some(texts) = self.filter.texts() else {
            return Vec::new();
        };
        let columns = columns.iter().enumerate();
        columns
            .filter(|(_, column)| texts.filter_kind(column).is_none())
            .map(|(at, _)| at)
            .collect()
    }

    /// Filter… of a column's menu: under its head, with the condition the filter has on the key.
    pub fn open_filter(&mut self, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(shown), Some(texts)) = (&self.data.shown, self.filter.texts().cloned()) else {
            return;
        };
        let Some(column) = self.columns(cx).into_iter().nth(col) else {
            return;
        };
        let Some(kind) = texts.filter_kind(&column) else {
            return;
        };
        let table = shown.table.clone();
        let text = self.filter.field.text(cx);
        let setup = Setup {
            key: column.name().into(),
            type_name: column.type_name.clone().into(),
            kind,
            current: texts.read_condition(&text, &column),
            check: {
                let (texts, column) = (texts.clone(), column.clone());
                Rc::new(move |comparison| texts.write_condition(&text, &column, comparison).err())
            },
        };
        let entity = cx.new(|cx| DocumentFilterBox::new(setup, window, cx));
        self.close_box(false, window, cx);
        let events = cx.subscribe_in(
            &entity,
            window,
            move |this, _, event: &DocumentBoxEvent, window, cx| match event {
                DocumentBoxEvent::Apply(comparison) => {
                    this.close_box(true, window, cx);
                    this.apply(&column, comparison, window, cx);
                }
                DocumentBoxEvent::Cancel => this.close_box(true, window, cx),
                DocumentBoxEvent::Dismissed => this.close_box(false, window, cx),
            },
        );
        entity.update(cx, |filter_box, cx| filter_box.focus(window, cx));
        table.update(cx, |table, cx| {
            ResultGrid::show_box(table, col, entity.clone().into(), cx)
        });
        self.filter.box_open = Some(OpenBox {
            _entity: entity,
            _events: events,
        });
        cx.notify();
    }

    /// `back`: the keys go back to the grid.
    pub(super) fn close_box(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter.box_open.take().is_none() {
            return;
        }
        if let Some(shown) = &self.data.shown {
            shown.table.update(cx, |table, cx| {
                ResultGrid::close_filter(table, back, window, cx)
            });
        }
        cx.notify();
    }

    fn apply(
        &mut self,
        column: &DocumentColumn,
        comparison: &DocumentComparison,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.filter.field.text(cx);
        let written = self
            .filter
            .texts()
            .map(|texts| texts.write_condition(&text, column, comparison));
        match written {
            Some(Ok(text)) => self.put_filter(text, window, cx),
            // The text was edited while the box was open.
            Some(Err(problem)) => {
                let problem = FilterProblem::new(sentences(&problem.to_string()), Vec::new());
                self.set_filter_problem(Some(problem), cx);
            }
            None => {}
        }
    }
}

/// Count.
impl DocumentsView {
    /// The server can be asked how many documents the filter of the grid keeps.
    pub fn can_count(&self) -> bool {
        let filtered = self.data.shown.as_ref().is_some_and(|shown| {
            let state = &shown.status.state;
            shown.sent.filter.is_some()
                && matches!(state, RunState::Reading | RunState::CapReached(_))
        });
        filtered
            && self.filter.count.is_none()
            && self.data.documents.is_some()
            && self.data.work.is_none()
    }

    pub fn is_counting(&self) -> bool {
        self.filter.counting.is_some()
    }

    pub fn count(&mut self, cx: &mut Context<Self>) {
        if !self.can_count() || self.is_counting() {
            return;
        }
        let (Some(shown), Some(documents)) = (&self.data.shown, self.data.documents.clone()) else {
            return;
        };
        let read = DocumentRead::Find {
            filter: shown.sent.filter.clone(),
            order: Vec::new(),
        };
        let name = self.name();
        let asking = cx
            .global::<EngineBridge>()
            .spawn(async move { documents.count(&name, read).await });
        let task = cx.spawn(async move |this, cx| {
            let counted = asking.await;
            let _ = this.update(cx, |this, cx| {
                this.filter.counting = None;
                match counted {
                    Ok(Ok(count)) => this.filter.count = Some(count),
                    Ok(Err(Error::Cancelled)) | Err(_) => {}
                    Ok(Err(error)) => this.failed(DocumentsPage::Data, &error, cx),
                }
                cx.notify();
            });
        });
        self.filter.counting = Some(Work::new(String::new(), task, cx));
        cx.notify();
    }
}

/// What the driver says of a text as the lines of the app have it; `sent` when `⌘↵` was to send it.
pub(super) fn text_problem(problem: &TextProblem, sent: bool) -> FilterProblem {
    let said = match &problem.kind {
        TextProblemKind::Syntax(message) => sentences(message),
        TextProblemKind::Stage(stage) => sentences(&stage.to_string()),
    };
    let said = match sent {
        true => format!("{said} {}", t!("point_filter.nothing_sent")),
        false => said,
    };
    FilterProblem::new(said, vec![problem.at.clone()])
}

/// A message of the driver, ``the `{` is not closed; write …``, as sentences without the marks
/// around names.
pub(crate) fn sentences(message: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    let mut starts = !message.starts_with("querydo");
    let mut chars = message.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '`' => {
                quoted = !quoted;
                // A name keeps its letters.
                starts = false;
            }
            ';' if !quoted && chars.peek() == Some(&' ') => {
                if !out.ends_with(['.', '?', '!']) {
                    out.push('.');
                }
                starts = true;
            }
            '$' if starts => {
                starts = false;
                out.push('$');
            }
            c if starts && c.is_alphabetic() => {
                out.extend(c.to_uppercase());
                starts = false;
            }
            c => out.push(c),
        }
    }
    if !out.ends_with(['.', '?', '!']) {
        out.push('.');
    }
    out
}

/// `$gtt` of `unknown operator: $gtt`.
pub(super) fn operator_named(message: &str) -> Option<String> {
    let mut words = message.split(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$'));
    let word = words.find(|word| word.len() > 1 && word.starts_with('$'))?;
    Some(word.to_owned())
}

/// The strip over the documents: the way back from an id followed, the keys they are sorted by, the
/// FILTER field and what changes all that it finds, unless the connection was deleted.
pub fn bar(
    view: &Entity<DocumentsView>,
    change_all: Option<AnyElement>,
    window: &Window,
    cx: &mut Context<MainWindow>,
) -> Option<AnyElement> {
    let read = view.read(cx);
    if read.is_deleted() {
        return None;
    }
    let field = read.filter_text();
    let (editor, open) = (field.editor.clone(), field.expanded);
    let look = FieldLook {
        which: BarField::Documents,
        focused: editor.focus_handle(cx).is_focused(window),
        problem: field.problem.as_ref().map(|problem| problem.text.clone()),
        open,
        cut: (!open)
            .then(|| table_tab::cut_text(&editor, window, cx))
            .flatten(),
        editor,
        grow: 1.,
    };
    let back = read.back().map(|back| back.title.clone());
    let back = back.map(|title| table_tab::back_button(title, cx));
    let sorted = sort::chips(view, cx);
    let tokens = tokens(cx);
    let strip = h_flex()
        .id("documents-bar")
        .test_support()
        .flex_none()
        .min_w_0()
        .items_start()
        .gap(px(6.))
        .text_size(px(TEXT_SM))
        .px(px(10.))
        .py(px(6.))
        .bg(color(tokens.panel))
        .border_b_1()
        .border_color(color(tokens.line))
        .capture_action(cx.listener(|this, _: &Undo, window, cx| {
            let view = this.active_documents().cloned();
            if view.is_some_and(|view| view.update(cx, |view, cx| view.undo_replaced(window, cx))) {
                cx.stop_propagation();
            }
        }))
        .children(back)
        .children(sorted)
        .child(table_tab::field_box(look, cx))
        .children(change_all);
    Some(strip.into_any_element())
}

/// In place of the grid when nothing matches: why, when the app can tell, and what to do.
pub(super) fn no_match(mistaken: Option<&MistakenKey>, cx: &Context<MainWindow>) -> AnyElement {
    let why = mistaken.map(|mistaken| {
        let (key, kind) = (&mistaken.key, mistaken.holds);
        t!("document_filter.compares_text", key = key, kind = kind).into()
    });
    let button = |id: &'static str, label: SharedString| {
        crate::result_view::small_button(id, None, label, cx)
    };
    let fix = mistaken.filter(|mistaken| mistaken.fixed.is_some());
    let fix = fix.map(|mistaken| {
        let label = t!("document_filter.use_kind", kind = mistaken.holds);
        button("documents-use-kind", label.into()).on_click(cx.listener(|this, _, window, cx| {
            this.with_documents(window, cx, |view, window, cx| view.fix_filter(window, cx))
        }))
    });
    let clear = button("documents-clear-filter", t!("filter.clear_filter").into()).on_click(
        cx.listener(|this, _, window, cx| {
            this.with_documents(window, cx, |view, window, cx| view.clear_filter(window, cx))
        }),
    );
    ui::empty::empty(
        "documents-no-match",
        t!("document_filter.no_match"),
        why,
        cx,
    )
    .child(h_flex().gap(px(8.)).children(fix).child(clear))
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{operator_named, sentences};

    #[test]
    fn the_drivers_words_become_sentences() {
        for (message, said) in [
            (
                "querydo does not run JavaScript here; write the date itself, for example ISODate(\"2026-12-23\")",
                "querydo does not run JavaScript here. Write the date itself, for example ISODate(\"2026-12-23\").",
            ),
            (
                "`paid` is not a value; put text in quotes: 'paid'",
                "paid is not a value. Put text in quotes: 'paid'.",
            ),
            (
                "querydo does not know `ObjectID`; did you mean `ObjectId`?",
                "querydo does not know ObjectID. Did you mean ObjectId?",
            ),
            ("the `{` is not closed", "The { is not closed."),
            ("`a; b` is not a value", "a; b is not a value."),
            (
                "$out writes to a collection",
                "$out writes to a collection.",
            ),
        ] {
            assert_eq!(sentences(message), said);
        }
    }

    #[test]
    fn the_operator_the_server_names_is_found() {
        let named = |message| operator_named(message);
        assert_eq!(named("unknown operator: $gtt").as_deref(), Some("$gtt"));
        assert_eq!(named("'$in' needs an array").as_deref(), Some("$in"));
        assert_eq!(named("costs 5 $"), None);
        assert_eq!(named("bad value"), None);
    }
}
