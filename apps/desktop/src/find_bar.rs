//! The find bar over the editor of a tab: one per tab, with Replace in a query tab and not in a DDL
//! tab. The editor's own search stays off: it would paint the matches in the selection's color.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{
    EditorState, Input, InputEvent, InputState, OverviewRulerDecoration,
    OverviewRulerDecorationCollection, OverviewRulerLane, RangeDecoration,
    RangeDecorationCollection, RangeDecorationStyle,
};
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rust_i18n::t;

use crate::dialog::{self, Dismiss};
use crate::find::{Invalid, Options, Pattern};
use crate::theme::{ICON_SM, TEXT_SM, color, solid, tokens};
use crate::tree::count_text;
use crate::ui::button::{self, Look};
use crate::ui::tooltip::{self, Tooltip};
use crate::ui::{self, Size};

/// One line of the bar: 28 and 8 above and below, and its line under.
pub const HEIGHT: f32 = 46.;
const FIELD_WIDTH: f32 = 360.;
/// Of the ids of the editor's bar: `find-input`, `find-case`…
const PREFIX: &str = "find";
/// `warn` at 55 %, the marks of the matches Find is not at (`.ticks i`).
const MARK_ALPHA: u32 = 0x8C;

/// What the editor paints for the bar, in this order: the selection Find in Selection keeps,
/// every match, the match the bar is at and its border, and the marks on the scrollbar track.
struct Paint {
    scope: RangeDecorationCollection,
    all: RangeDecorationCollection,
    current: RangeDecorationCollection,
    frame: RangeDecorationCollection,
    marks: OverviewRulerDecorationCollection,
}

pub struct FindBar {
    editor: Entity<EditorState>,
    can_replace: bool,
    open: bool,
    replacing: bool,
    query: Entity<InputState>,
    replacement: Entity<InputState>,
    options: Options,
    /// Find in Selection is on: the selection is the first range of `Paint::scope`, which the
    /// editor keeps in step with edits.
    in_selection: bool,
    pattern: Result<Option<Pattern>, Invalid>,
    matches: Vec<Range<usize>>,
    current: Option<usize>,
    /// After Replace All, until the next key in the bar or the editor.
    replaced: Option<usize>,
    /// The bar's own edit: its change keeps `replaced`.
    editing: bool,
    /// The match the bar last selected in the editor: Find leaves the query alone while that is
    /// the selection, rather than taking it for a new query.
    selected: Option<Range<usize>>,
    paint: Option<Paint>,
    /// As last drawn, with the line of Replace or of an error.
    drawn: Rc<Cell<Pixels>>,
    _subscriptions: Vec<Subscription>,
}

impl FindBar {
    pub fn new(
        editor: Entity<EditorState>,
        can_replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(t!("find.placeholder")));
        let replacement =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("find.replace_placeholder")));
        let subscriptions = vec![
            cx.subscribe_in(
                &query,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        this.replaced = None;
                        this.refresh(true, cx);
                    }
                    InputEvent::PressEnter {
                        secondary: false,
                        shift,
                    } => this.step(!shift, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &replacement,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        this.replaced = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter {
                        secondary: false,
                        shift: false,
                    } => this.replace(window, cx),
                    _ => {}
                },
            ),
            cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && this.open {
                    if !std::mem::take(&mut this.editing) {
                        this.replaced = None;
                    }
                    this.refresh(false, cx);
                }
            }),
            // The option Find in Selection follows the editor's selection.
            cx.observe(&editor, |this, _, cx| {
                if this.open {
                    cx.notify();
                }
            }),
            cx.observe_global::<gpui_kit::component::Theme>(|this, cx| {
                if this.open {
                    this.repaint(cx);
                }
            }),
        ];
        Self {
            editor,
            can_replace,
            open: false,
            replacing: false,
            query,
            replacement,
            options: Options::default(),
            in_selection: false,
            pattern: Ok(None),
            matches: Vec::new(),
            current: None,
            replaced: None,
            editing: false,
            selected: None,
            paint: None,
            drawn: Rc::default(),
            _subscriptions: subscriptions,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Something was typed to find: Find Next and Find Previous have a query to go on with.
    pub fn has_query(&self, cx: &App) -> bool {
        !self.query.read(cx).value().is_empty()
    }

    /// The room the bar takes over the editor: none while it is closed.
    pub fn height(&self) -> Pixels {
        if self.open {
            self.drawn.get().max(px(HEIGHT))
        } else {
            px(0.)
        }
    }

    pub fn matches(&self) -> &[Range<usize>] {
        &self.matches
    }

    pub fn current(&self) -> Option<Range<usize>> {
        self.current.map(|at| self.matches[at].clone())
    }

    /// The selection Find in Selection searches, while it is on.
    pub fn scope(&self, cx: &App) -> Option<Range<usize>> {
        if !self.in_selection {
            return None;
        }
        self.paint
            .as_ref()
            .and_then(|paint| paint.scope.get_ranges(cx).into_iter().next())
    }

    /// The ranges the editor paints in the tint of every match.
    pub fn painted(&self, cx: &App) -> Vec<Range<usize>> {
        self.paint
            .as_ref()
            .map(|paint| paint.all.get_ranges(cx))
            .unwrap_or_default()
    }

    /// Find (`⌘F`) or Replace (`⌥⌘F`; Find in a DDL tab). A selection over more than one line turns
    /// Find in Selection on; one inside a line goes into the field.
    pub fn show(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (text, selection) = {
            let editor = self.editor.read(cx);
            (editor.value(), editor.selected_range())
        };
        let selected = &text[selection.clone()];
        // Find again on the match the bar went to keeps the query and the scope as they are.
        if self.selected.as_ref() != Some(&selection) {
            if selected.contains('\n') {
                self.set_scope(Some(selection), cx);
            } else {
                if !selected.is_empty() {
                    let selected = selected.to_owned();
                    self.query
                        .update(cx, |query, cx| query.set_value(selected, window, cx));
                }
                self.set_scope(None, cx);
            }
        }
        self.open = true;
        self.replaced = None;
        if replace && self.can_replace {
            self.replacing = true;
        }
        let field = if replace && self.can_replace && !self.query.read(cx).value().is_empty() {
            &self.replacement
        } else {
            &self.query
        };
        field.update(cx, |field, cx| {
            field.focus(window, cx);
            field.select_all(window, cx);
        });
        self.refresh(false, cx);
    }

    /// `Esc` or ×: the text to find stays for the next time and for `⌘G`.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.replaced = None;
        self.set_scope(None, cx);
        self.matches.clear();
        self.current = None;
        self.repaint(cx);
        self.editor
            .update(cx, |editor, cx| editor.focus(window, cx));
        cx.notify();
    }

    /// The next match after the selection, or the one before it, round from the end of the
    /// text to its start; with the bar closed too, as `⌘G` does in the apps of macOS.
    pub fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.open {
            self.search(cx);
        }
        let count = self.matches.len();
        if count == 0 {
            return;
        }
        let selection = self.editor.read(cx).selected_range();
        let on = self.current.filter(|&at| self.matches[at] == selection);
        let next = match (on, forward) {
            (Some(at), true) => (at + 1) % count,
            (Some(at), false) => (at + count - 1) % count,
            (None, true) => self
                .matches
                .iter()
                .position(|found| found.start >= selection.end)
                .unwrap_or(0),
            (None, false) => self
                .matches
                .iter()
                .rposition(|found| found.end <= selection.start)
                .unwrap_or(count - 1),
        };
        self.current = Some(next);
        self.select_current(cx);
        if self.open {
            self.repaint(cx);
        }
        cx.notify();
    }

    /// Replace: the match the bar is at, then on to the next (`↵` in the field of Replace).
    pub fn replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_replace || !self.open {
            return;
        }
        let (Ok(Some(pattern)), Some(at)) = (&self.pattern, self.current) else {
            return;
        };
        let found = self.matches[at].clone();
        let text = self.editor.read(cx).value();
        let with = self.replacement.read(cx).value();
        let new = pattern.replacement(&text, found.clone(), &with);
        let after = found.start + new.len();
        self.editing = true;
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(found, cx);
            editor.replace(new, window, cx);
        });
        self.search(cx);
        if !self.matches.is_empty() {
            let next = self
                .matches
                .iter()
                .position(|found| found.start >= after)
                .unwrap_or(0);
            self.current = Some(next);
            self.select_current(cx);
        }
        self.repaint(cx);
        cx.notify();
    }

    /// Replace All: one edit, so one step of Undo; the count shows until the next key.
    pub fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_replace || !self.open {
            return;
        }
        let Ok(Some(pattern)) = &self.pattern else {
            return;
        };
        let text = self.editor.read(cx).value();
        let with = self.replacement.read(cx).value();
        let Some((span, new)) = pattern.replace_all(&text, &self.matches, &with) else {
            return;
        };
        let count = self.matches.len();
        let scope = self.scope(cx).map(|scope| {
            let end = scope.end + new.len() - span.len().min(scope.end + new.len());
            scope.start..end
        });
        let scroll = self.editor.read(cx).scroll_offset();
        self.editing = true;
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(span.clone(), cx);
            editor.replace(new, window, cx);
            editor.set_selected_range(span.start..span.start, cx);
            editor.set_scroll_offset(scroll, cx);
        });
        if scope.is_some() {
            self.set_scope(scope, cx);
        }
        self.replaced = Some(count);
        self.refresh(false, cx);
    }

    fn set_scope(&mut self, scope: Option<Range<usize>>, cx: &mut Context<Self>) {
        self.in_selection = scope.is_some();
        let fill = color(tokens(cx).sel_strong);
        let paint = self.paint(cx);
        paint.scope.set(
            scope
                .map(|scope| {
                    RangeDecoration::new(scope)
                        .with_style(RangeDecorationStyle::Fill)
                        .with_color(fill)
                })
                .into_iter()
                .collect(),
            cx,
        );
    }

    fn toggle_in_selection(&mut self, cx: &mut Context<Self>) {
        if self.in_selection {
            self.set_scope(None, cx);
        } else {
            let selection = self.editor.read(cx).selected_range();
            if selection.is_empty() {
                return;
            }
            self.set_scope(Some(selection), cx);
        }
        self.replaced = None;
        self.refresh(false, cx);
    }

    fn toggle(&mut self, option: Flip, cx: &mut Context<Self>) {
        let on = option(&mut self.options);
        *on = !*on;
        self.replaced = None;
        self.refresh(true, cx);
    }

    /// Finds again: after a key in the field (`select`: the editor goes to the match the bar is
    /// at), an edit of the text, or a changed option.
    fn refresh(&mut self, select: bool, cx: &mut Context<Self>) {
        self.search(cx);
        let selection = self.editor.read(cx).selected_range();
        self.current = (!self.matches.is_empty()).then(|| {
            self.matches
                .iter()
                .position(|found| found.start >= selection.start)
                .unwrap_or(0)
        });
        if select && self.current.is_some() {
            self.select_current(cx);
        }
        self.repaint(cx);
        cx.notify();
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value();
        self.pattern = Pattern::new(&query, self.options);
        let text = self.editor.read(cx).value();
        let within = self
            .scope(cx)
            .filter(|scope| scope.end <= text.len())
            .unwrap_or(0..text.len());
        self.matches = match &self.pattern {
            Ok(Some(pattern)) => pattern.matches(&text, within),
            _ => Vec::new(),
        };
        self.current = self.current.filter(|&at| at < self.matches.len());
    }

    fn select_current(&mut self, cx: &mut Context<Self>) {
        if let Some(found) = self.current() {
            self.selected = Some(found.clone());
            self.editor
                .update(cx, |editor, cx| editor.set_selected_range(found, cx));
        }
    }

    fn paint(&mut self, cx: &mut Context<Self>) -> &Paint {
        if self.paint.is_none() {
            self.paint = Some(self.editor.update(cx, |editor, cx| Paint {
                scope: editor.create_range_decorations_collection(Vec::new(), cx),
                all: editor.create_range_decorations_collection(Vec::new(), cx),
                current: editor.create_range_decorations_collection(Vec::new(), cx),
                frame: editor.create_range_decorations_collection(Vec::new(), cx),
                marks: editor.create_overview_ruler_decorations_collection(Vec::new(), cx),
            }));
        }
        self.paint.as_ref().unwrap()
    }

    /// The tints are solid over `bg`, so a match on the band of the statement Run runs is the same
    /// yellow as anywhere else.
    fn repaint(&mut self, cx: &mut Context<Self>) {
        let tokens = tokens(cx);
        let fill = |token: u32| color(solid(token, tokens.bg));
        let (every, at, warn) = (fill(tokens.find), fill(tokens.find_cur), color(tokens.warn));
        let faint = color(tokens.warn & !0xFF | MARK_ALPHA);
        let shown = if self.open { &self.matches[..] } else { &[] };
        let current = self.current().filter(|_| self.open);
        let in_selection = self.in_selection;
        let painted = |range: &Range<usize>, style, color| {
            RangeDecoration::new(range.clone())
                .with_style(style)
                .with_color(color)
        };
        let all: Vec<_> = shown
            .iter()
            .map(|found| painted(found, RangeDecorationStyle::Fill, every))
            .collect();
        let text = self.editor.read(cx).value();
        let marks: Vec<_> = runs(&text, shown)
            .into_iter()
            .map(|run| (run, faint))
            .chain(current.clone().map(|found| (found, warn)))
            .map(|(range, color)| {
                OverviewRulerDecoration::new(range)
                    .with_lane(OverviewRulerLane::Full)
                    .with_color(color)
            })
            .collect();
        let paint = self.paint(cx);
        paint.all.set(all, cx);
        paint.current.set(
            current
                .iter()
                .map(|found| painted(found, RangeDecorationStyle::Fill, at))
                .collect(),
            cx,
        );
        paint.frame.set(
            current
                .iter()
                .map(|found| painted(found, RangeDecorationStyle::Frame, warn))
                .collect(),
            cx,
        );
        paint.marks.set(marks, cx);
        if !in_selection {
            paint.scope.clear(cx);
        }
    }

    /// `3 of 14`, `No results`, `—` for a pattern that is not valid, `Replaced 14`; nothing
    /// before there is a query.
    fn count(&self) -> Option<Count> {
        match self.replaced {
            Some(count) => Some(Count::Replaced(count)),
            None => count(&self.pattern, self.matches.len(), self.current),
        }
    }

    fn options(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selecting = !self.editor.read(cx).selected_range().is_empty();
        let in_selection_off = !self.in_selection && !selecting;
        let label: SharedString = t!("find.in_selection").into();
        let mut tip = Tooltip::new("find-in-selection-tooltip", label.clone());
        if in_selection_off {
            tip = tip.note(t!("find.select_first"));
        }
        let in_selection = tooltip::around(
            "find-in-selection-tip",
            button::off(
                button::keeps_focus(button::option(
                    "find-in-selection",
                    IconName::SquareDashedText,
                    label,
                    self.in_selection,
                    cx,
                )),
                in_selection_off,
            )
            .on_click(cx.listener(|this, _, _, cx| this.toggle_in_selection(cx))),
            tip,
        );
        h_flex()
            .gap(px(6.))
            .children(options(PREFIX, self.options, Self::toggle, cx))
            .child(in_selection)
    }

    fn replace_line(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = tokens(cx).panel;
        h_flex()
            .id("replace-line")
            .test_support()
            .gap(px(6.))
            .child(
                ui::input::input(&self.replacement, "replace-input", Size::Regular)
                    .w(px(FIELD_WIDTH))
                    .flex_none(),
            )
            .child(
                button::regular(
                    "replace-one",
                    None,
                    t!("find.replace"),
                    Look::Plain,
                    panel,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.replace(window, cx))),
            )
            .child(
                button::regular(
                    "replace-all",
                    None,
                    t!("find.replace_all"),
                    Look::Plain,
                    panel,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.replace_all(window, cx))),
            )
    }
}

/// The matches as marks on the scrollbar track: one for each run of lines next to each other
/// that have a match. The track has fewer pixels than a long text has lines, and a mark per match
/// would cost the editor a lookup each (40,000 for `s` in 10,000 lines).
fn runs(text: &str, matches: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    let mut line_end = 0;
    for found in matches {
        let joins = runs.last().is_some_and(|_| {
            // The match starts on the line the run ends on, or on the next one.
            found.start <= line_end || !text[line_end + 1..found.start].contains('\n')
        });
        match runs.last_mut() {
            Some(run) if joins => run.end = found.end,
            _ => runs.push(found.clone()),
        }
        line_end = text[found.end..]
            .find('\n')
            .map_or(text.len(), |at| found.end + at);
    }
    runs
}

/// What the field says after the text (`.ct`).
pub(crate) enum Count {
    /// `3 of 14`, `—`.
    Plain(SharedString),
    /// `No results`, in `err`.
    None,
    /// `Replaced 14`, in `ok`.
    Replaced(usize),
    /// The search has run 300 ms: a spinner and `Counting…`.
    Counting,
}

/// `3 of 14`, `No results`, `—` for a pattern that is not valid; nothing before there is a
/// query.
pub(crate) fn count(
    pattern: &Result<Option<Pattern>, Invalid>,
    found: usize,
    current: Option<usize>,
) -> Option<Count> {
    match pattern {
        Err(_) => Some(Count::Plain("—".into())),
        Ok(None) => None,
        Ok(Some(_)) if found == 0 => Some(Count::None),
        Ok(Some(_)) => {
            let at = count_text(current.map_or(0, |at| at + 1));
            let of = count_text(found);
            Some(Count::Plain(t!("find.count", at = at, of = of).into()))
        }
    }
}

/// The field is red for a pattern that is not valid or finds nothing.
pub(crate) fn bad(pattern: &Result<Option<Pattern>, Invalid>, found: usize) -> bool {
    match pattern {
        Err(_) => true,
        Ok(Some(_)) => found == 0,
        Ok(None) => false,
    }
}

/// The bar: one line 46 high, and the line of Replace or of an error under it. `drawn` gets the
/// height it was drawn at.
pub(crate) fn frame(prefix: &str, drawn: &Rc<Cell<Pixels>>, cx: &App) -> Stateful<Div> {
    let tokens = tokens(cx);
    v_flex()
        .id(format!("{prefix}-bar"))
        .key_context(dialog::CONTEXT)
        .flex_none()
        .min_h(px(HEIGHT))
        .justify_center()
        .gap(px(6.))
        .px(px(10.))
        .py(px(8.))
        .bg(color(tokens.panel))
        .border_b_1()
        .border_color(color(tokens.line))
        .text_color(cx.theme().foreground)
        .relative()
        .child(
            canvas(|_, _, _| {}, {
                let drawn = drawn.clone();
                move |bounds, _, _, _| drawn.set(bounds.size.height)
            })
            .absolute()
            .size_full(),
        )
}

/// The field to find with, 360 wide, and its count.
pub(crate) fn field(
    query: &Entity<InputState>,
    prefix: &str,
    count: Option<Count>,
    bad: bool,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let tokens = tokens(cx);
    let focused = query.focus_handle(cx).is_focused(window);
    let count = count.map(|count| {
        let (text, fg) = match &count {
            Count::Plain(text) => (text.clone(), tokens.fg),
            Count::None => (t!("find.none").into(), tokens.err),
            Count::Replaced(replaced) => (
                t!("find.replaced", count = count_text(*replaced)).into(),
                tokens.ok,
            ),
            Count::Counting => (t!("find.counting").into(), tokens.fg2),
        };
        let label = div()
            .id(format!("{prefix}-count"))
            .test_support()
            .aria_label(text.clone())
            .flex_none()
            .font_weight(FontWeight::MEDIUM)
            .text_color(color(fg));
        match count {
            Count::Counting => label.child(ui::spinner::waiting(text, cx)),
            _ => label.child(text),
        }
    });
    let input: Input = ui::input::input(query, format!("{prefix}-input"), Size::Regular).prefix(
        Icon::new(IconName::Search)
            .size(px(ICON_SM))
            .text_color(color(tokens.fg2)),
    );
    let err = color(tokens.err);
    let input = input
        .when_some(count, |input, count| input.suffix(count))
        .w_full()
        .when(bad, |input| input.focus_bordered(false).border_color(err));
    // The ring is drawn over the field: a shadow under it shows through the field's
    // background, which is not opaque in the dark theme.
    div()
        .relative()
        .w(px(FIELD_WIDTH))
        .flex_none()
        .child(input)
        .when(bad && focused, |field| {
            field.child(div().absolute().inset(px(-1.)).border_1().border_color(err))
        })
}

/// The option a button turns on or off.
pub(crate) type Flip = fn(&mut Options) -> &mut bool;

/// Match Case, Match Whole Word, Use Regular Expression (`.tg`).
pub(crate) fn options<V: 'static>(
    prefix: &str,
    options: Options,
    toggle: fn(&mut V, Flip, &mut Context<V>),
    cx: &mut Context<V>,
) -> [Stateful<Div>; 3] {
    let option = |id: &str,
                  icon: IconName,
                  label: SharedString,
                  on: bool,
                  flip: fn(&mut Options) -> &mut bool| {
        let id = format!("{prefix}-{id}");
        tooltip::around(
            format!("{id}-tip"),
            button::keeps_focus(button::option(id.clone(), icon, label.clone(), on, cx))
                .on_click(cx.listener(move |this, _, _, cx| toggle(this, flip, cx))),
            Tooltip::new(format!("{id}-tooltip"), label),
        )
    };
    [
        option(
            "case",
            IconName::CaseSensitive,
            t!("find.match_case").into(),
            options.case,
            |options| &mut options.case,
        ),
        option(
            "word",
            IconName::WholeWord,
            t!("find.whole_word").into(),
            options.word,
            |options| &mut options.word,
        ),
        option(
            "regex",
            IconName::Regex,
            t!("find.regex").into(),
            options.regex,
            |options| &mut options.regex,
        ),
    ]
}

/// Previous Match and Next Match, off while there is none.
pub(crate) fn steps<V: 'static>(
    prefix: &str,
    none: bool,
    step: fn(&mut V, bool, &mut Context<V>),
    cx: &mut Context<V>,
) -> impl IntoElement {
    let button =
        |id: &str, icon: IconName, label: SharedString, keys: &'static str, forward: bool| {
            let id = format!("{prefix}-{id}");
            tooltip::around(
                format!("{id}-tip"),
                button::off(
                    button::keeps_focus(button::square(id.clone(), icon, label.clone(), false, cx)),
                    none,
                )
                .on_click(cx.listener(move |this, _, _, cx| step(this, forward, cx))),
                Tooltip::new(format!("{id}-tooltip"), label).keys(keys),
            )
        };
    h_flex()
        .gap(px(6.))
        .child(button(
            "previous",
            IconName::ChevronUp,
            t!("find.previous").into(),
            "cmd-shift-g",
            false,
        ))
        .child(button(
            "next",
            IconName::ChevronDown,
            t!("find.next").into(),
            "cmd-g",
            true,
        ))
}

/// × closes the bar, as `Esc` does.
pub(crate) fn close<V: 'static>(
    prefix: &str,
    close: fn(&mut V, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> impl IntoElement {
    let id = format!("{prefix}-close");
    let label: SharedString = t!("find.close").into();
    tooltip::around(
        format!("{id}-tip"),
        button::keeps_focus(button::square(
            id.clone(),
            IconName::Close,
            label.clone(),
            false,
            cx,
        ))
        .on_click(cx.listener(move |this, _, window, cx| close(this, window, cx))),
        Tooltip::new(format!("{id}-tooltip"), label).keys("escape"),
    )
}

/// The line under the bar that says what is wrong with a pattern.
pub(crate) fn error(
    prefix: &str,
    pattern: &Result<Option<Pattern>, Invalid>,
    cx: &App,
) -> Option<impl IntoElement> {
    let Err(invalid) = pattern else {
        return None;
    };
    let text = invalid.text();
    Some(
        div()
            .id(format!("{prefix}-error"))
            .test_support()
            .aria_label(SharedString::from(text.clone()))
            .pl(px(2.))
            .text_size(px(TEXT_SM))
            .text_color(color(tokens(cx).err))
            .child(text),
    )
}

impl Render for FindBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let replacing = self.replacing && self.can_replace;
        let replace: SharedString = t!("find.replace").into();
        let bad = self.replaced.is_none() && bad(&self.pattern, self.matches.len());
        frame(PREFIX, &self.drawn, cx)
            .test_support()
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close(window, cx)))
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(field(&self.query, PREFIX, self.count(), bad, window, cx))
                    .child(self.options(cx))
                    .child(steps(PREFIX, self.matches.is_empty(), Self::step, cx))
                    .child(div().flex_1())
                    .when(self.can_replace, |line| {
                        line.child(tooltip::around(
                            "find-replace-tip",
                            button::keeps_focus(button::square(
                                "find-replace",
                                IconName::Replace,
                                replace.clone(),
                                replacing,
                                cx,
                            ))
                            .on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.replacing = !this.replacing;
                                    cx.notify();
                                },
                            )),
                            Tooltip::new("find-replace-tooltip", replace).keys("alt-cmd-f"),
                        ))
                    })
                    .child(close(PREFIX, Self::close, cx)),
            )
            .when(replacing, |bar| bar.child(self.replace_line(cx)))
            .children(error(PREFIX, &self.pattern, cx))
    }
}
