//! Pipeline, the part of a tab of documents beside Data: the stages as typed, which the server runs
//! when asked and never by itself, all of them or up to one. A stage that writes, that never ends or
//! that the driver does not know is marked while it is typed, and is not sent.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{
    Editor, EditorState, InputEvent, Paste, TextDecoration, TextDecorationCollection,
};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{
    DocumentBytes, DocumentColumn, Error, PipelineText, StageProblemKind, TextProblem,
    TextProblemKind,
};
use qd_store::{DocumentsPage, SavedConnection};
use rust_i18n::t;

use super::filter::{CHECK_AFTER, known_keys, operator_named, text_problem};
use super::sort::asked_order;
use super::{Changed, DocumentsView, Sent};
use crate::collection_filter::problem_line;
use crate::filter_field::{FilterProblem, decorate, underline};
use crate::grid::Served;
use crate::result_view::small_button;
use crate::suggest::{self, DocumentPart, Suggest};
use crate::table_tab::STRIP;
use crate::theme::{self, HIT, ICON_SM, TEXT_SM, TEXT_XS, color, tokens};
use crate::ui::tooltip::{self, Tooltip};
use crate::ui::{self, Tone, message};
use crate::window::MainWindow;

/// The text of a tab that has none yet, and where its caret goes.
const BLANK: &str = "[\n  \n]";
const BLANK_CARET: usize = 4;
/// How much a stage that did not run is dimmed.
const DIMMED: f32 = 0.5;
/// The arrows stand here, left of the line numbers.
const ARROWS: f32 = 26.;

/// How far a pipeline runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Upto {
    End,
    /// Counted from 0.
    Stage(usize),
}

/// What was sent of the stages typed.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Ran {
    /// Those sent.
    pub stages: Vec<DocumentBytes>,
    of: usize,
    /// The name of the last one sent.
    last: String,
    /// The documents come out of them as the collection has them.
    pub keeps: bool,
}

impl Ran {
    /// The run stopped before the last stage: how many it ran, of how many, and the last of them.
    pub fn stopped_after(&self) -> Option<(usize, usize, &str)> {
        let sent = self.stages.len();
        (sent < self.of).then_some((sent, self.of, &self.last))
    }

    /// Over the documents of a run that stopped before the last stage. `narrow`: without the stages
    /// that did not run, which are dimmed.
    fn said(&self, narrow: bool) -> Option<SharedString> {
        let (sent, of, stage) = self.stopped_after()?;
        if narrow {
            return Some(t!("pipeline.after_short", sent = sent, of = of, stage = stage).into());
        }
        let after = t!("pipeline.after", sent = sent, of = of, stage = stage);
        let (from, to) = (sent + 1, of);
        let rest = match to - from {
            0 => t!("pipeline.not_run_one", from = from),
            1 => t!("pipeline.not_run_two", from = from, to = to),
            _ => t!("pipeline.not_run_more", from = from, to = to),
        };
        Some(format!("{after} {rest}").into())
    }
}

/// A line under the editor.
struct Said {
    problem: FilterProblem,
    /// The stage meant, and the word it takes the place of.
    fix: Option<(Range<usize>, &'static str)>,
}

pub(super) struct Pipeline {
    editor: Entity<EditorState>,
    suggest: Entity<Suggest>,
    /// The text as the driver last read it, and what it made of it.
    text: SharedString,
    read: PipelineText,
    said: Option<Said>,
    marks: Option<TextDecorationCollection>,
    dims: Option<TextDecorationCollection>,
    /// The editor gave its place to the documents.
    collapsed: bool,
    _checking: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Pipeline {
    pub fn new(text: &str, window: &mut Window, cx: &mut Context<DocumentsView>) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(true)
                .folding(false)
                .indent_guides(false)
                .scroll_beyond_last_line(Some(0))
                .cursor_surrounding_lines(Some(0))
                .language(crate::highlight::DOCUMENT);
            // A line of the text is a line of the editor, for the arrows beside it.
            editor.set_soft_wrap(false, window, cx);
            editor.set_highlighter_factory(crate::highlight::factory(), cx);
            let (text, caret) = match text.is_empty() {
                true => (BLANK, BLANK_CARET),
                false => (text, 0),
            };
            editor.set_value(text.to_owned(), window, cx);
            editor.set_selected_range(caret..caret, cx);
            editor
        });
        let keys = known_keys(DocumentPart::Pipeline, cx);
        let suggest = cx.new(|cx| Suggest::of_documents(editor.clone(), keys, cx));
        let subscriptions = vec![
            cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.stages_edited(cx);
                }
            }),
            // The stage with the cursor, and how far the text is scrolled.
            cx.observe(&editor, |_, _, cx| cx.notify()),
        ];
        Self {
            editor,
            suggest,
            text: SharedString::default(),
            read: PipelineText::default(),
            said: None,
            marks: None,
            dims: None,
            collapsed: false,
            _checking: None,
            _subscriptions: subscriptions,
        }
    }

    /// The stage of the cursor.
    fn at_cursor(&self, cx: &App) -> Option<usize> {
        let cursor = self.editor.read(cx).cursor();
        let cursor = self.text.floor_char_boundary(cursor);
        stage_at(&self.text, &self.read.places, cursor)
    }
}

/// The stage of the cursor: the one it is in, else the last one on its line before it, else the
/// first one there.
fn stage_at(text: &str, places: &[Range<usize>], cursor: usize) -> Option<usize> {
    let inside = |at: &Range<usize>| at.start <= cursor && cursor <= at.end;
    places.iter().position(inside).or_else(|| {
        let start = text[..cursor].rfind('\n').map_or(0, |at| at + 1);
        let end = text[cursor..]
            .find('\n')
            .map_or(text.len(), |at| cursor + at);
        let on_line = |at: &Range<usize>| at.start <= end && at.end >= start;
        let first = places.iter().position(on_line)?;
        let before = places
            .iter()
            .rposition(|at| on_line(at) && at.end <= cursor);
        Some(before.unwrap_or(first))
    })
}

/// The lines a stage begins on, from 0, each with the last stage that does.
fn arrows(text: &str, places: &[Range<usize>]) -> Vec<(usize, usize)> {
    let mut arrows: Vec<(usize, usize)> = Vec::new();
    let (mut line, mut from) = (0, 0);
    for (stage, at) in places.iter().enumerate() {
        line += text[from..at.start].matches('\n').count();
        from = at.start;
        match arrows.last_mut() {
            Some(last) if last.0 == line => last.1 = stage,
            _ => arrows.push((line, stage)),
        }
    }
    arrows
}

/// Nothing but the brackets.
fn is_blank(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_whitespace() || matches!(c, '[' | ']'))
}

/// The driver's words for `problem`; `sent` when Run was to send the text.
fn said(problem: &TextProblem, text: &str, sent: bool) -> Said {
    let mut line = text_problem(problem, sent);
    let mut fix = None;
    if let TextProblemKind::Stage(StageProblemKind::Unknown { stage, near }) = &problem.kind {
        let unknown = match sent {
            true => t!("pipeline.unknown_unsent", stage = stage),
            false => t!("pipeline.unknown", stage = stage),
        };
        line.text = match near {
            Some(near) => format!("{unknown} {}", t!("pipeline.near", stage = near)).into(),
            None => unknown.into(),
        };
        // The name may stand in quotes, which stay.
        let word = text
            .get(problem.at.clone())
            .and_then(|word| word.find(&**stage));
        fix = word.zip(*near).map(|(at, near)| {
            let start = problem.at.start + at;
            (start..start + stage.len(), near)
        });
    }
    Said { problem: line, fix }
}

impl DocumentsView {
    pub fn pipeline_editor(&self) -> &Entity<EditorState> {
        &self.stages.editor
    }

    pub fn pipeline_suggest(&self) -> &Entity<Suggest> {
        &self.stages.suggest
    }

    /// The editor takes the focus when Pipeline is in front.
    pub fn is_editing(&self) -> bool {
        self.record.page == DocumentsPage::Pipeline && !self.stages.collapsed
    }

    /// What the line under the editor says.
    pub fn pipeline_problem(&self) -> Option<&SharedString> {
        self.stages.said.as_ref().map(|said| &said.problem.text)
    }

    /// The stage Run to Stage runs up to.
    pub fn stage_at_cursor(&self, cx: &App) -> Option<usize> {
        self.stages.at_cursor(cx)
    }

    /// Run to Stage has a stage to run up to, and nothing is on its way.
    pub fn can_run_to_stage(&self, cx: &App) -> bool {
        let free = !self.is_reading() && !self.is_over();
        self.record.page == DocumentsPage::Pipeline && free && self.stage_at_cursor(cx).is_some()
    }

    /// Run Again: as far as the documents shown came.
    pub fn upto_again(&self) -> Upto {
        let shown = self.pipeline.shown.as_ref();
        let ran = shown.and_then(|shown| shown.sent.ran.as_ref());
        let stages = self.stages.read.places.len();
        match ran.and_then(|ran| ran.stopped_after()) {
            Some((sent, ..)) if sent <= stages => Upto::Stage(sent - 1),
            _ => Upto::End,
        }
    }

    fn stages_edited(&mut self, cx: &mut Context<Self>) {
        self.read_stages(cx);
        self.say(None, cx);
        self.dim(cx);
        let text = match is_blank(&self.stages.text) {
            true => "",
            false => &self.stages.text,
        };
        if self.record.pipeline != text {
            self.record.pipeline = text.to_owned();
            cx.emit(Changed);
        }
        self.stages._checking = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CHECK_AFTER).await;
                let waits = this.update(cx, |this, cx| {
                    // A name half typed is being chosen from the menu.
                    let choosing = this.stages.suggest.read(cx).is_open();
                    if !choosing {
                        this.check_stages(cx);
                    }
                    choosing
                });
                if !matches!(waits, Ok(true)) {
                    return;
                }
            }
        }));
        cx.notify();
    }

    pub(super) fn read_stages(&mut self, cx: &App) {
        let text = self.stages.editor.read(cx).value();
        let texts = self.filter.texts();
        self.stages.read = texts.map_or_else(Default::default, |texts| texts.read_pipeline(&text));
        self.stages.text = text;
    }

    /// Marks what cannot be sent of the text, which is not sent here either.
    pub(super) fn check_stages(&mut self, cx: &mut Context<Self>) {
        self.stages._checking = None;
        let problem = self.stages.read.problem.as_ref();
        let said = problem.map(|problem| said(problem, &self.stages.text, false));
        self.say(said, cx);
    }

    fn say(&mut self, said: Option<Said>, cx: &mut Context<Self>) {
        let stages = &mut self.stages;
        let problem = said.as_ref().map(|said| &said.problem);
        underline(&mut stages.marks, &stages.editor, problem, cx);
        stages.said = said;
        cx.notify();
    }

    /// Before a paste: a whole pipeline takes the place of the brackets that wait for stages, instead
    /// of ending up inside them.
    fn before_paste(&mut self, cx: &mut Context<Self>) {
        let pasted = cx.read_from_clipboard().and_then(|item| item.text());
        let whole = pasted.is_some_and(|text| text.trim_start().starts_with('['));
        if whole && is_blank(&self.stages.text) {
            self.stages.editor.update(cx, |editor, cx| {
                editor.set_selected_range(0..editor.value().len(), cx);
            });
        }
    }

    /// Use $group: the name meant takes the place of the one typed, as an edit.
    pub fn fix_stage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((at, near)) = self.stages.said.as_ref().and_then(|said| said.fix.clone()) else {
            return;
        };
        self.stages.editor.update(cx, |editor, cx| {
            editor.set_selected_range(at, cx);
            editor.replace(near, window, cx);
            editor.focus(window, cx);
        });
    }

    /// Whether Data has a filter to start from; `Some(false)` for one that cannot be read.
    fn starts_from_filter(&self, cx: &App) -> Option<bool> {
        let text = self.filter.field.text(cx);
        match self.filter.texts()?.read_filter(&text) {
            Ok(filter) => filter.map(|_| true),
            Err(_) => Some(false),
        }
    }

    /// Start from Filter: the filter and the sort of Data go before the stages, as an edit.
    pub fn start_from_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let filter = self.filter.field.text(cx);
        let order = asked_order(&self.record.order);
        let text = self.stages.editor.read(cx).value();
        let texts = self.filter.texts();
        let Some(edit) = texts.and_then(|texts| texts.start_pipeline(&text, &filter, &order))
        else {
            return;
        };
        let caret = edit.replace.start + edit.cursor;
        self.stages.editor.update(cx, |editor, cx| {
            editor.set_selected_range(edit.replace, cx);
            editor.replace(edit.text, window, cx);
            editor.set_selected_range(caret..caret, cx);
            editor.focus(window, cx);
        });
    }

    /// Run and Run to Stage. A text that cannot be read as far as it is to run stays unsent.
    pub fn run_stages(
        &mut self,
        upto: Upto,
        saved: &SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pipeline.work.is_some() || self.is_over() {
            return;
        }
        self.stages
            .suggest
            .update(cx, |suggest, cx| suggest.close(cx));
        self.set_database(saved.config.kind, cx);
        let Some(sent) = self.stages_upto(upto, cx) else {
            return;
        };
        self.start(DocumentsPage::Pipeline, sent, saved, window, cx);
        self.dim(cx);
    }

    fn stages_upto(&mut self, upto: Upto, cx: &mut Context<Self>) -> Option<Sent> {
        self.read_stages(cx);
        let text = self.stages.text.clone();
        let read = &self.stages.read;
        let ready = match upto {
            Upto::End => read.problem.is_none(),
            Upto::Stage(stage) => stage < read.stages.len(),
        };
        if !ready {
            let problem = read.problem.as_ref();
            let said = problem.map(|problem| said(problem, &text, true));
            self.stages._checking = None;
            // The mark is in the text.
            self.stages.collapsed = false;
            self.say(said, cx);
            return None;
        }
        let sent = match upto {
            Upto::End => &read.stages[..],
            Upto::Stage(stage) => &read.stages[..=stage],
        };
        let ran = Ran {
            stages: sent.iter().map(|stage| stage.stage.clone()).collect(),
            of: read.places.len(),
            last: sent
                .last()
                .map(|stage| stage.name.clone())
                .unwrap_or_default(),
            keeps: sent.iter().all(|stage| stage.keeps),
        };
        // What the server said of the last run goes, and a stage after these keeps its mark.
        self.check_stages(cx);
        Some(Sent {
            text: text.into(),
            ran: Some(ran),
            ..Sent::default()
        })
    }

    /// The stages of a pipeline of the history take the place of those typed, as an edit; `up_to`:
    /// how many of them ran.
    pub(super) fn fill_stages(
        &mut self,
        text: &str,
        up_to: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stages.collapsed = false;
        self.stages.editor.update(cx, |editor, cx| {
            if editor.value() != text {
                editor.set_selected_range(0..editor.value().len(), cx);
                editor.replace(text.to_owned(), window, cx);
            }
        });
        self.read_stages(cx);
        // Run to Stage then runs as far as they did.
        let last = up_to.and_then(|up_to| self.stages.read.places.get(up_to.checked_sub(1)?));
        let caret = last.map_or(0, |last| last.start);
        self.stages.editor.update(cx, |editor, cx| {
            editor.set_selected_range(caret..caret, cx);
        });
    }

    /// The documents of the read under way are those of the collection.
    pub(super) fn keeps_documents(&self) -> bool {
        let ran = self
            .pipeline
            .sent
            .as_ref()
            .and_then(|sent| sent.ran.as_ref());
        ran.is_some_and(|ran| ran.keeps)
    }

    /// The server's words when `error` is about the stages it was sent.
    pub(super) fn pipeline_refused(
        &mut self,
        error: &Error,
        cx: &mut Context<Self>,
    ) -> Option<SharedString> {
        let reason = self.filter.texts()?.refused(error)?;
        let server = self.pipeline.documents.as_ref();
        let database = server.map_or("", |documents| &documents.server().product);
        let text = t!("pipeline.refused", database = database, reason = reason);
        let mut problem = FilterProblem::new(text, Vec::new());
        problem.word = operator_named(reason);
        let text = problem.text.clone();
        self.say(Some(Said { problem, fix: None }), cx);
        Some(text)
    }

    /// Dims the stages the documents did not go through, as long as the text is the one sent.
    pub(super) fn dim(&mut self, cx: &mut Context<Self>) {
        let part = &self.pipeline;
        let sent = match &part.work {
            Some(_) => part.sent.as_ref(),
            None => part.shown.as_ref().map(|shown| &shown.sent),
        };
        let (text, places) = (&self.stages.text, &self.stages.read.places);
        let past = sent.filter(|sent| *text == sent.text).and_then(|sent| {
            let first = places.get(sent.ran.as_ref()?.stages.len())?;
            Some(first.start..places.last()?.end)
        });
        let style = HighlightStyle {
            fade_out: Some(DIMMED),
            ..Default::default()
        };
        let dims = past.map(|past| TextDecoration::new(past, style));
        let stages = &mut self.stages;
        decorate(
            &mut stages.dims,
            &stages.editor,
            dims.into_iter().collect(),
            cx,
        );
    }

    /// The heads of what a pipeline gave: a stage sorts and filters there.
    pub(super) fn piped(&self, sent: &Sent, columns: &[DocumentColumn]) -> Served {
        let off = |why: SharedString| (0..columns.len()).map(|at| (at, why.clone())).collect();
        Served {
            arrows: Vec::new(),
            empty: t!("pipeline.none").into(),
            ask: Rc::new(|_, _, _| {}),
            unfilterable: off(t!("pipeline.no_filter").into()),
            filtered: Vec::new(),
            unsortable: off(t!("pipeline.no_sort").into()),
            added: self.added(DocumentsPage::Pipeline, columns),
            links: self.linked(DocumentsPage::Pipeline, sent, columns),
            score: None,
            no_similar: None,
        }
    }

    /// The button at the end of the strip, and a press on the one line it leaves.
    fn collapse(&mut self, collapsed: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.stages.collapsed = collapsed;
        let editor = self.stages.editor.focus_handle(cx);
        if !collapsed {
            window.focus(&editor, cx);
        } else if editor.contains_focused(window, cx) {
            let grid = self.pipeline.shown.as_ref();
            match grid.map(|shown| shown.table.read(cx).focus_handle(cx)) {
                Some(grid) => window.focus(&grid, cx),
                None => window.blur(cx),
            }
        }
        cx.notify();
    }
}

/// The line that says which stage the documents came out of.
pub(super) fn after_line(ran: &Ran, narrow: bool, cx: &App) -> Option<AnyElement> {
    let text = ran.said(narrow)?;
    Some(message::plain("pipeline-after", Tone::Info, text, cx))
}

/// Where the documents of a run will be.
pub(super) fn not_run(cx: &App) -> AnyElement {
    let hint = t!(
        "pipeline.not_run",
        run = crate::shortcuts::label("cmd-enter"),
        to_stage = crate::shortcuts::label("cmd-shift-enter")
    );
    ui::empty::empty(
        "pipeline-not-run",
        t!("pipeline.results"),
        Some(hint.into()),
        cx,
    )
    .into_any_element()
}

/// Whether the arrows stand where the editor scrolled to in this frame, which it knows only once it
/// is laid out.
fn follow_scroll(
    view: &Entity<DocumentsView>,
    drawn: Pixels,
    cx: &App,
) -> impl IntoElement + use<> {
    let (view, editor) = (view.entity_id(), view.read(cx).stages.editor.clone());
    canvas(
        move |_, _, cx| {
            if editor.read(cx).scroll_offset().y != drawn {
                cx.defer(move |cx| cx.notify(view));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
}

/// The strip and the editor over the documents of Pipeline, `height` high and at least `least`, and
/// what is wrong with the text. `drawn` is told how high the editor is.
pub fn pane(
    view: &Entity<DocumentsView>,
    height: Pixels,
    least: Pixels,
    drawn: Rc<Cell<(Pixels, Pixels)>>,
    cx: &mut Context<MainWindow>,
) -> Vec<AnyElement> {
    let read = view.read(cx);
    let collapsed = read.stages.collapsed;
    let line = read.stages.said.as_ref().map(|said| {
        let fix = said.fix.as_ref().map(|(_, near)| {
            let label = t!("pipeline.use_stage", stage = near);
            small_button("pipeline-fix", None, label.into(), cx)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.with_documents(window, cx, |view, window, cx| view.fix_stage(window, cx))
                }))
                .into_any_element()
        });
        problem_line("pipeline-problem", said.problem.text.clone(), fix, cx)
    });
    let mut pane = vec![head(view, cx)];
    if collapsed {
        drawn.set((px(0.), drawn.get().1));
    } else {
        let area = canvas(
            |_, _, _| {},
            move |area, _, _, _| drawn.set((area.size.height, drawn.get().1)),
        );
        let pasted = view.clone();
        let editor = h_flex().id("pipeline-pane").test_support();
        let editor = suggest::keys(editor, &view.read(cx).stages.suggest)
            .capture_action(move |_: &Paste, _, cx| {
                pasted.update(cx, |view, cx| view.before_paste(cx));
            })
            .relative()
            .items_stretch()
            .h(height)
            .flex_shrink(1.)
            .min_h(least)
            .child(area.absolute().size_full())
            .child(gutter(view, cx))
            .child(
                div().flex_1().min_w_0().h_full().child(
                    Editor::new(&view.read(cx).stages.editor)
                        .appearance(false)
                        .h_full()
                        .font_family(theme::code_font(cx))
                        .text_size(px(theme::code_text(cx)))
                        .line_height(px(theme::editor_line(cx))),
                ),
            );
        let scrolled = view.read(cx).stages.editor.read(cx).scroll_offset().y;
        pane.push(
            editor
                .child(follow_scroll(view, scrolled, cx))
                .into_any_element(),
        );
        let under = div().flex_none().h(px(1.)).bg(color(tokens(cx).line));
        pane.push(under.into_any_element());
    }
    pane.extend(line);
    pane
}

fn head(view: &Entity<DocumentsView>, cx: &mut Context<MainWindow>) -> AnyElement {
    let tokens = tokens(cx);
    let read = view.read(cx);
    let collapsed = read.stages.collapsed;
    let stages = match read.stages.read.places.len() {
        0 => t!("pipeline.stages_none"),
        1 => t!("pipeline.stages_one"),
        stages => t!("pipeline.stages", count = stages),
    };
    let one_line = collapsed.then(|| {
        let lines: Vec<&str> = read.stages.text.lines().map(str::trim).collect();
        let text = lines.join(" ");
        let view = view.clone();
        div()
            .id("pipeline-line")
            .test_support()
            .aria_label(text.clone())
            .flex_1()
            .min_w_0()
            .truncate()
            .cursor_text()
            .font_family(theme::code_font(cx))
            .text_size(px(theme::code_text_sm(cx)))
            .text_color(color(tokens.fg))
            .child(text)
            .on_click(move |_, window, cx| {
                view.update(cx, |view, cx| view.collapse(false, window, cx))
            })
    });
    let (icon, label) = match collapsed {
        true => (IconName::ChevronsUpDown, t!("data.expand")),
        false => (IconName::ChevronsDownUp, t!("data.collapse")),
    };
    let label: SharedString = label.into();
    let toggled = view.clone();
    let toggle = ui::button::keeps_focus(ui::button::square(
        "pipeline-collapse",
        icon,
        label.clone(),
        false,
        cx,
    ))
    .size(px(HIT))
    .on_click(move |_, window, cx| {
        toggled.update(cx, |view, cx| view.collapse(!collapsed, window, cx))
    });
    let stages: SharedString = stages.into();
    let starts = read.starts_from_filter(cx).filter(|_| !collapsed);
    let start = starts.map(|can| {
        let tip = match can {
            true => t!("pipeline.start_tip"),
            false => t!("pipeline.start_off"),
        };
        let label = t!("pipeline.start");
        let start = small_button("pipeline-start", None, label.into(), cx).on_click(cx.listener(
            |this, _, window, cx| {
                this.with_documents(window, cx, |view, window, cx| {
                    view.start_from_filter(window, cx)
                })
            },
        ));
        tooltip::around(
            "pipeline-start-tip",
            ui::button::off(start, !can),
            Tooltip::new("pipeline-start-tooltip", tip),
        )
    });
    h_flex()
        .id("pipeline-head")
        .test_support()
        .flex_none()
        .h(px(STRIP))
        .pl(px(12.))
        .pr(px(8.))
        .gap(px(8.))
        .bg(color(tokens.panel))
        .border_b_1()
        .border_color(color(tokens.line))
        .text_size(px(TEXT_SM))
        .text_color(color(tokens.fg2))
        .child(
            div()
                .flex_none()
                .text_size(px(TEXT_XS))
                .font_weight(FontWeight::SEMIBOLD)
                .child(t!("pipeline.title").into_owned()),
        )
        .child(
            div()
                .id("pipeline-stages")
                .test_support()
                .aria_label(stages.clone())
                .flex_none()
                .child(stages),
        )
        .map(|head| match one_line {
            Some(line) => head.child(line),
            None => head.child(div().flex_1()),
        })
        .children(start)
        .child(tooltip::around(
            "pipeline-collapse-tip",
            toggle,
            Tooltip::new("pipeline-collapse-tooltip", label),
        ))
        .into_any_element()
}

/// The arrows beside the lines a stage begins on.
fn gutter(view: &Entity<DocumentsView>, cx: &mut Context<MainWindow>) -> impl IntoElement + use<> {
    let tokens = tokens(cx);
    let (fg, hover) = (color(tokens.fg), color(tokens.hover));
    let read = view.read(cx);
    let scrolled = read.stages.editor.read(cx).scroll_offset().y;
    let line_height = theme::editor_line(cx);
    let top = gpui_kit::component::Size::default().input_py() + scrolled;
    let at_cursor = read.stage_at_cursor(cx);
    let off = read.is_reading() || read.is_over();
    let arrows = arrows(&read.stages.text, &read.stages.read.places);
    let arrows = arrows.into_iter().map(|(line, stage)| {
        let label: SharedString = match stage {
            0 => t!("pipeline.run_first").into(),
            _ => t!("pipeline.run_upto", to = stage + 1).into(),
        };
        let run = gpui_kit::base::Button::new(("pipeline-run", stage))
            .accessibility_label(label.clone())
            .w(px(ARROWS - 6.))
            .h(px(line_height))
            .justify_center()
            .text_color(color(match at_cursor == Some(stage) {
                true => tokens.fg,
                false => tokens.fg2,
            }))
            .hover(move |style| style.bg(hover).text_color(fg))
            .child(
                Icon::new(IconName::StepForward)
                    .size(px(ICON_SM))
                    .flex_none(),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.run_stages(Upto::Stage(stage), window, cx)
            }));
        tooltip::around(
            ("pipeline-run-tip", stage),
            ui::button::off(ui::button::keeps_focus(run), off),
            Tooltip::new(("pipeline-run-tooltip", stage), label),
        )
        .absolute()
        .left(px(4.))
        .top(top + px(line as f32 * line_height))
    });
    v_flex()
        .id("pipeline-arrows")
        .test_support()
        .relative()
        .flex_none()
        .w(px(ARROWS))
        .h_full()
        .overflow_hidden()
        .children(arrows.collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use qd_core::{DocumentBytes, StageProblemKind, TextProblem, TextProblemKind};

    use super::{Ran, arrows, is_blank, said, stage_at};

    /// Every `{…}` of a line that has no other inside.
    fn places(text: &str) -> Vec<std::ops::Range<usize>> {
        let starts = text.match_indices('{');
        starts
            .map(|(at, _)| at..at + text[at..].find('}').unwrap() + 1)
            .collect()
    }

    #[test]
    fn the_stage_of_the_cursor_is_the_one_it_stands_in() {
        let text = "[ // all\n  {a}, {b},\n  {c\n   d},\n\n  // {\n]";
        let text = text.replace("// {", "// x");
        let places = places(&text);
        assert_eq!(places.len(), 3);
        let at = |cursor: usize| stage_at(&text, &places, cursor);
        let of = |word: &str| text.find(word).unwrap();
        assert_eq!(at(0), None);
        assert_eq!(at(of("{a")), Some(0));
        assert_eq!(at(of(", {b")), Some(0));
        assert_eq!(at(of(" {b")), Some(0));
        assert_eq!(at(of("{b")), Some(1));
        // Before the first one of its line, and after the last.
        assert_eq!(at(of("  {a")), Some(0));
        assert_eq!(at(of(",\n  {c") + 1), Some(1));
        assert_eq!(at(of("   d")), Some(2));
        assert_eq!(at(of("d}") + 3), Some(2));
        assert_eq!(at(of("\n\n") + 1), None);
        assert_eq!(at(of("// x")), None);
        assert_eq!(at(text.len()), None);
        assert_eq!(stage_at("", &[], 0), None);
    }

    #[test]
    fn a_line_has_one_arrow_for_the_last_stage_that_begins_there() {
        assert_eq!(arrows("[]", &[]), []);
        let text = "[\n  {a}, {b},\n  {c\n  },\n  {d}]";
        assert_eq!(arrows(text, &places(text)), [(1, 1), (2, 2), (4, 3)]);
        assert_eq!(arrows("[{a}]", &places("[{a}]")), [(0, 0)]);
    }

    #[test]
    fn brackets_alone_are_no_pipeline() {
        for text in ["", "[]", "[\n  \n]", " [ "] {
            assert!(is_blank(text), "{text:?}");
        }
        assert!(!is_blank("[{$limit: 1}]"));
        assert!(!is_blank("[ // all\n]"));
    }

    #[test]
    fn the_line_says_which_stages_did_not_run() {
        let ran = |sent, of| Ran {
            stages: vec![DocumentBytes(Vec::new()); sent],
            of,
            last: "$match".into(),
            keeps: true,
        };
        let said = |sent, of| ran(sent, of).said(false).map(String::from);
        assert_eq!(said(3, 3), None);
        assert_eq!(said(0, 0), None);
        assert_eq!(
            said(1, 2).unwrap(),
            "Documents after stage 1 of 2, $match. Stage 2 did not run."
        );
        assert_eq!(
            said(1, 3).unwrap(),
            "Documents after stage 1 of 3, $match. Stages 2 and 3 did not run."
        );
        assert_eq!(
            said(1, 5).unwrap(),
            "Documents after stage 1 of 5, $match. Stages 2–5 did not run."
        );
        let short = ran(1, 3).said(true).map(String::from);
        assert_eq!(short.unwrap(), "After stage 1 of 3, $match.");
    }

    #[test]
    fn a_name_almost_known_has_its_fix() {
        let unknown = |text: &str, near| {
            let at = text.find(['\'', '$']).unwrap();
            let end = text.find(':').unwrap();
            let stage = "$grop".to_owned();
            let problem = TextProblem {
                kind: TextProblemKind::Stage(StageProblemKind::Unknown { stage, near }),
                at: at..end,
            };
            let typed = said(&problem, text, false);
            let run = said(&problem, text, true);
            let put = typed.fix.map(|(at, near)| {
                let mut text = text.to_owned();
                text.replace_range(at, near);
                text
            });
            (typed.problem.text, run.problem.text, put)
        };
        let (typed, run, put) = unknown("[{$grop: {}}]", Some("$group"));
        assert_eq!(typed, "querydo does not know $grop. Did you mean $group?");
        assert_eq!(
            run,
            "querydo does not know $grop, so it was not sent. Did you mean $group?"
        );
        assert_eq!(put.as_deref(), Some("[{$group: {}}]"));
        let (_, _, put) = unknown("[{'$grop': {}}]", Some("$group"));
        assert_eq!(put.as_deref(), Some("[{'$group': {}}]"));
        let (typed, _, put) = unknown("[{$grop: {}}]", None);
        assert_eq!(typed, "querydo does not know $grop.");
        assert_eq!(put, None);
    }
}
