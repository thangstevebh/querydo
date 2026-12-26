//! Menus: one look for the menu of a picker and for the menu of a right click. Rows 24 high with 12
//! px of margin; the row under the pointer or the keys is in the accent. ↑ ↓ Home End move, `Enter`
//! chooses, `Esc` closes the menu and nothing else. A menu of more than 12 items has a filter field
//! at the top; a shorter one jumps to the first item that starts with the letters typed, as the
//! menus of macOS. An item can open a menu of its own beside it: → or the pointer opens it, ← and
//! `Esc` close it.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::input::{InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Choose, Close, CloseSub, Down, First, LIST, Last, MENU, OpenSub, Size, Up};
use crate::theme::{HIT, ICON, ICON_SM, TEXT, TEXT_SM, TEXT_XS, color, tokens};

/// A menu with more items than this has a filter field.
pub const FILTER_AFTER: usize = 12;

/// The rows of a longer menu scroll: twelve rows and the lines between their groups fit.
const MAX_ROWS_HEIGHT: f32 = 320.;

/// Kept free between a menu and the edges of the window.
const MARGIN: f32 = 8.;
/// The lines around the rows and the space over and under them.
const FRAME: f32 = 10.;

/// Letters typed within this time make one prefix, as in the menus of macOS.
const TYPED_PAUSE: Duration = Duration::from_millis(1000);

type Handler = Rc<dyn Fn(&mut Window, &mut App)>;
type Nothing = Rc<dyn Fn(&str) -> SharedString>;

/// What a menu keeps while it is open: the row the keys point at, the filter, the letters
/// typed. The view that opens the menu holds it and drops it on close.
pub struct MenuState {
    focus: FocusHandle,
    /// Where the focus was before the menu took it: a picker, the tree, the editor.
    previous: Option<FocusHandle>,
    highlight: Option<usize>,
    filter: Option<Entity<InputState>>,
    typing: Typing,
    scroll: ScrollHandle,
    /// The menu an item opened beside this one.
    sub: Option<Entity<MenuState>>,
    /// Where the panel was drawn: a press there is not outside the menu that opened it.
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    _subscription: Option<Subscription>,
}

/// The letters typed into a menu with no filter field.
#[derive(Default)]
struct Typing {
    typed: String,
    at: Option<Instant>,
}

impl Typing {
    /// The prefix typed so far with `letter` added, or `letter` alone after a pause.
    fn letter(&mut self, letter: &str, now: Instant) -> String {
        if self
            .at
            .is_none_or(|at| now.duration_since(at) > TYPED_PAUSE)
        {
            self.typed.clear();
        }
        self.typed.push_str(&letter.to_lowercase());
        self.at = Some(now);
        self.typed.clone()
    }
}

impl MenuState {
    /// `items` is how many the menu holds, `checked` the one that holds the current value: the
    /// keys start there.
    fn new(
        filtered: bool,
        checked: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = filtered.then(|| cx.new(|cx| InputState::new(window, cx)));
        let subscription = filter.as_ref().map(|filter| {
            cx.subscribe(filter, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.highlight = Some(0);
                    cx.notify();
                }
            })
        });
        Self {
            focus: cx.focus_handle(),
            previous: window.focused(cx),
            highlight: checked,
            filter,
            typing: Typing::default(),
            scroll: ScrollHandle::new(),
            sub: None,
            bounds: Rc::default(),
            _subscription: subscription,
        }
    }

    /// The menu an item opened beside this one, while open.
    pub fn sub(&self) -> Option<&Entity<MenuState>> {
        self.sub.as_ref()
    }

    /// Where the focus was before the menu took it.
    pub fn previous(&self) -> Option<&FocusHandle> {
        self.previous.as_ref()
    }

    pub fn has_filter(&self) -> bool {
        self.filter.is_some()
    }

    pub fn query(&self, cx: &App) -> String {
        self.filter
            .as_ref()
            .map(|filter| filter.read(cx).value().trim().to_lowercase())
            .unwrap_or_default()
    }

    /// The row the keys point at, among the rows shown.
    pub fn highlight(&self) -> Option<usize> {
        self.highlight
    }

    fn set_highlight(&mut self, highlight: Option<usize>, cx: &mut Context<Self>) {
        if self.highlight != highlight {
            self.highlight = highlight;
            cx.notify();
        }
    }

    /// The keys moved the highlight: its row comes into view. `child` maps a row to its place
    /// among the children of the rows, lines included.
    fn reveal(&mut self, highlight: Option<usize>, child: &[usize], cx: &mut Context<Self>) {
        if let Some(&at) = highlight.and_then(|ix| child.get(ix)) {
            self.scroll.scroll_to_item(at);
        }
        self.set_highlight(highlight, cx);
    }
}

/// Opens a menu of `items` rows with the focus in it: in its filter field when it has one.
pub fn open(
    items: usize,
    checked: Option<usize>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<MenuState> {
    open_filtered(items > FILTER_AFTER, checked, window, cx)
}

/// [`open`] for a menu that says itself whether it has a filter field: the connections of Copy
/// Tables have one past 10.
pub fn open_filtered(
    filtered: bool,
    checked: Option<usize>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<MenuState> {
    let state = cx.new(|cx| MenuState::new(filtered, checked, window, cx));
    let (filter, focus) = {
        let state = state.read(cx);
        (state.filter.clone(), state.focus.clone())
    };
    match filter {
        Some(filter) => filter.update(cx, |filter, cx| filter.focus(window, cx)),
        None => window.focus(&focus, cx),
    }
    state
}

/// Opens the menu of an item of `parent`, of `items` rows, with the focus in it.
pub fn open_sub(parent: &Entity<MenuState>, items: usize, window: &mut Window, cx: &mut App) {
    if parent.read(cx).sub.is_some() {
        return;
    }
    let sub = open(items, Some(0), window, cx);
    parent.update(cx, |parent, cx| {
        parent.sub = Some(sub);
        cx.notify();
    });
}

/// Closes the menu an item of `parent` opened; the focus goes back to `parent`.
pub fn close_sub(parent: &Entity<MenuState>, window: &mut Window, cx: &mut App) {
    let sub = parent.update(cx, |parent, cx| {
        cx.notify();
        parent.sub.take()
    });
    if let Some(sub) = sub {
        restore_focus(&sub, window, cx);
    }
}

/// Gives the focus back to where it was when the menu opened. The view calls it when it drops
/// the menu.
pub fn restore_focus(state: &Entity<MenuState>, window: &mut Window, cx: &mut App) {
    if let Some(previous) = state.read(cx).previous.clone() {
        window.focus(&previous, cx);
    }
}

/// One row of a menu.
pub struct MenuItem {
    id: ElementId,
    label: SharedString,
    checked: Option<bool>,
    icon: Option<IconName>,
    lead: Option<AnyElement>,
    trail: Option<SharedString>,
    end: Option<AnyElement>,
    detail: Option<SharedString>,
    /// More words the filter finds the item by, unmarked: a connection's folders.
    also: Option<SharedString>,
    keys: Option<SharedString>,
    danger: bool,
    disabled: bool,
    italic: bool,
    strong: bool,
    rule_before: bool,
    /// A line over the item that names it and those after it, as Total in the Group menu of the
    /// Visual tab.
    section: Option<SharedString>,
    on_choose: Option<Handler>,
    /// Opens a menu beside it: `on_choose` opens it, and the menu that holds the item stays.
    opens: bool,
    sub: Option<Menu>,
}

impl MenuItem {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            checked: None,
            icon: None,
            lead: None,
            trail: None,
            end: None,
            detail: None,
            also: None,
            keys: None,
            danger: false,
            disabled: false,
            italic: false,
            strong: false,
            rule_before: false,
            section: None,
            on_choose: None,
            opens: false,
            sub: None,
        }
    }

    /// The item opens a menu beside it (a `›` on its right), drawn when `sub` is given: its
    /// `on_choose` opens it with [`open_sub`].
    pub fn opens(mut self, sub: Option<Menu>) -> Self {
        self.opens = true;
        self.sub = sub;
        self
    }

    /// A menu of choices: a column for ✓ before every row, ✓ on the current one.
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Something drawn before the label, after the icon: an environment's dot.
    pub fn lead(mut self, lead: impl IntoElement) -> Self {
        self.lead = Some(lead.into_any_element());
        self
    }

    /// A word on the right in the secondary color: the kind of database, Default.
    pub fn trail(mut self, trail: impl Into<SharedString>) -> Self {
        self.trail = Some(trail.into());
        self
    }

    /// Something drawn on the right, after the trail: an environment's label.
    pub fn end(mut self, end: impl IntoElement) -> Self {
        self.end = Some(end.into_any_element());
        self
    }

    /// A second line under the label on what the item does.
    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// The keys of the item, on the right.
    pub fn also(mut self, text: impl Into<SharedString>) -> Self {
        self.also = Some(text.into());
        self
    }

    pub fn keys(mut self, keys: impl Into<SharedString>) -> Self {
        self.keys = Some(keys.into());
        self
    }

    /// What cannot be undone, in red.
    pub fn danger(mut self, danger: bool) -> Self {
        self.danger = danger;
        self
    }

    /// Kept in its place, faded, and passed over by the keys.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// What is gone and kept only by name, as a deleted connection in History's filter.
    pub fn italic(mut self, italic: bool) -> Self {
        self.italic = italic;
        self
    }

    /// What names the rows under it, as the connection at the head of the Connection menu.
    pub fn strong(mut self, strong: bool) -> Self {
        self.strong = strong;
        self
    }

    /// A line above the row; a filtered menu leaves it out.
    pub fn section(mut self, text: impl Into<SharedString>) -> Self {
        self.section = Some(text.into());
        self
    }

    pub fn rule_before(mut self, rule: bool) -> Self {
        self.rule_before = rule;
        self
    }

    pub fn on_choose(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_choose = Some(Rc::new(handler));
        self
    }

    fn matches(&self, query: &str) -> Option<std::ops::Range<usize>> {
        if query.is_empty() {
            return Some(0..0);
        }
        let Some(start) = self.label.to_lowercase().find(query) else {
            return self
                .also
                .as_ref()
                .filter(|also| also.to_lowercase().contains(query))
                .map(|_| 0..0);
        };
        // Lowercase keeps the byte length of the letters an app name or a column has, so the
        // range holds in the label as written; a label where it does not stays unmarked.
        let end = start + query.len();
        self.label
            .get(start..end)
            .filter(|found| found.to_lowercase() == query)
            .map(|_| start..end)
            .or(Some(0..0))
    }
}

/// The panel of a menu. The view places it (under a picker, at the pointer) and closes it in
/// `on_close`, which `Esc`, a click outside and a choice call.
#[derive(IntoElement)]
pub struct Menu {
    id: ElementId,
    state: Entity<MenuState>,
    width: f32,
    items: Vec<MenuItem>,
    heading: Option<SharedString>,
    foot: Option<(ElementId, SharedString)>,
    on_close: Handler,
    nothing: Option<Nothing>,
    /// Opened by an item of another menu: ← closes it too.
    nested: bool,
    /// Every row shows, and they scroll only in a window too low for them: a menu of the menu row.
    full: bool,
}

impl Menu {
    pub fn new(
        id: impl Into<ElementId>,
        state: &Entity<MenuState>,
        width: f32,
        on_close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            state: state.clone(),
            width,
            items: Vec::new(),
            heading: None,
            foot: None,
            on_close: Rc::new(on_close),
            nothing: None,
            nested: false,
            full: false,
        }
    }

    /// The menu of an item of another menu, drawn beside it: ← closes it, as `Esc` does.
    pub fn nested(mut self) -> Self {
        self.nested = true;
        self
    }

    /// Every row shows: the rows do not scroll past twelve, only in a window too low for them.
    pub fn full(mut self) -> Self {
        self.full = true;
        self
    }

    pub fn item(mut self, item: MenuItem) -> Self {
        self.items.push(item);
        self
    }

    pub fn items(mut self, items: impl IntoIterator<Item = MenuItem>) -> Self {
        self.items.extend(items);
        self
    }

    /// A line over the rows that names them, as Transaction over the commit modes.
    pub fn heading(mut self, text: impl Into<SharedString>) -> Self {
        self.heading = Some(text.into());
        self
    }

    /// A note under the rows, past a rule, in small type that wraps: which rows the menu leaves
    /// out.
    pub fn foot(mut self, id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        self.foot = Some((id.into(), text.into()));
        self
    }

    /// What a filter that matches nothing says, from the text typed.
    pub fn nothing(mut self, text: impl Fn(&str) -> SharedString + 'static) -> Self {
        self.nothing = Some(Rc::new(text));
        self
    }
}

/// The next row the keys reach from `from`, passing over the ones that are off.
fn step(enabled: &[bool], from: Option<usize>, forward: bool) -> Option<usize> {
    let len = enabled.len();
    let candidates: Box<dyn Iterator<Item = usize>> = match (from, forward) {
        (None, true) => Box::new(0..len),
        (None, false) => Box::new((0..len).rev()),
        (Some(at), true) => Box::new(at + 1..len),
        (Some(at), false) => Box::new((0..at.min(len)).rev()),
    };
    let mut candidates = candidates;
    candidates.find(|&ix| enabled[ix]).or(from)
}

fn edge(enabled: &[bool], first: bool) -> Option<usize> {
    if first {
        enabled.iter().position(|&on| on)
    } else {
        enabled.iter().rposition(|&on| on)
    }
}

/// The first row from the top whose label starts with `prefix`.
fn starting_with(labels: &[(SharedString, bool)], prefix: &str) -> Option<usize> {
    labels
        .iter()
        .position(|(label, on)| *on && label.to_lowercase().starts_with(prefix))
}

impl RenderOnce for Menu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = tokens(cx);
        let state = self.state.read(cx);
        let query = state.query(cx);
        let filter = state.filter.clone();
        let focus = state.focus.clone();
        let checks = self.items.iter().any(|item| item.checked.is_some());
        let icons = self.items.iter().any(|item| item.icon.is_some());
        let shown: Vec<(MenuItem, std::ops::Range<usize>)> = self
            .items
            .into_iter()
            .filter_map(|item| {
                let found = item.matches(&query)?;
                Some((item, found))
            })
            .collect();
        let enabled: Rc<[bool]> = shown.iter().map(|(item, _)| !item.disabled).collect();
        let highlight = state
            .highlight
            .filter(|&ix| ix < shown.len())
            .and_then(|ix| {
                if enabled[ix] {
                    Some(ix)
                } else {
                    step(&enabled, Some(ix), true).filter(|&next| enabled[next])
                }
            });
        let handlers: Rc<[Option<Handler>]> = shown
            .iter()
            .map(|(item, _)| item.on_choose.clone())
            .collect();
        let opens: Rc<[bool]> = shown.iter().map(|(item, _)| item.opens).collect();
        let sub_bounds = state.sub.as_ref().map(|sub| sub.read(cx).bounds.clone());
        let bounds = state.bounds.clone();
        let labels: Rc<[(SharedString, bool)]> = shown
            .iter()
            .map(|(item, _)| (item.label.clone(), !item.disabled))
            .collect();
        let empty = shown.is_empty() && !query.is_empty();
        let filtering = !query.is_empty();
        let rules: Vec<bool> = shown
            .iter()
            .enumerate()
            .map(|(ix, (item, _))| item.rule_before && !filtering && ix > 0)
            .collect();
        let sections: Vec<Option<SharedString>> = shown
            .iter()
            .map(|(item, _)| item.section.clone().filter(|_| !filtering))
            .collect();
        let child: Rc<[usize]> = rules
            .iter()
            .zip(&sections)
            .scan(0, |at, (&rule, section)| {
                *at += usize::from(rule) + usize::from(section.is_some());
                let here = *at;
                *at += 1;
                Some(here)
            })
            .collect();
        let scroll = state.scroll.clone();
        let on_close = self.on_close.clone();

        let move_to = {
            let state = self.state.clone();
            let enabled = enabled.clone();
            let child = child.clone();
            move |forward: bool, cx: &mut App| {
                state.update(cx, |state, cx| {
                    let from = state.highlight.filter(|&ix| ix < enabled.len());
                    state.reveal(step(&enabled, from, forward), &child, cx);
                });
            }
        };
        let to_edge = {
            let state = self.state.clone();
            let enabled = enabled.clone();
            let child = child.clone();
            move |first: bool, cx: &mut App| {
                state.update(cx, |state, cx| {
                    state.reveal(edge(&enabled, first), &child, cx)
                });
            }
        };
        let choose = {
            let handlers = handlers.clone();
            let opens = opens.clone();
            let on_close = on_close.clone();
            move |window: &mut Window, cx: &mut App| {
                let Some(ix) = highlight else {
                    return;
                };
                if !opens.get(ix).copied().unwrap_or(false) {
                    on_close(window, cx);
                }
                if let Some(Some(handler)) = handlers.get(ix) {
                    handler(window, cx);
                }
            }
        };
        let open_sub = {
            let handlers = handlers.clone();
            let opens = opens.clone();
            move |window: &mut Window, cx: &mut App| {
                if let Some(ix) = highlight
                    && opens.get(ix).copied().unwrap_or(false)
                    && let Some(Some(handler)) = handlers.get(ix)
                {
                    handler(window, cx);
                }
            }
        };
        let close = {
            let filter = filter.clone();
            let on_close = on_close.clone();
            move |window: &mut Window, cx: &mut App| {
                // The first `Esc` clears what was typed, the next one closes.
                if let Some(filter) = &filter
                    && !filter.read(cx).value().is_empty()
                {
                    filter.update(cx, |filter, cx| filter.set_value("", window, cx));
                    return;
                }
                on_close(window, cx);
            }
        };
        let typed =
            {
                let state = self.state.clone();
                let labels = labels.clone();
                let child = child.clone();
                move |event: &KeyDownEvent, cx: &mut App| -> bool {
                    let keystroke = &event.keystroke;
                    let modifiers = keystroke.modifiers;
                    if modifiers.platform || modifiers.control || modifiers.alt {
                        return false;
                    }
                    let Some(letter) = keystroke.key_char.as_deref().filter(|text| {
                        text.chars().all(|c| c.is_alphanumeric()) && !text.is_empty()
                    }) else {
                        return false;
                    };
                    state.update(cx, |state, cx| {
                        let prefix = state.typing.letter(letter, Instant::now());
                        let found = starting_with(&labels, &prefix)
                            .or_else(|| starting_with(&labels, &letter.to_lowercase()));
                        if let Some(found) = found {
                            state.reveal(Some(found), &child, cx);
                        }
                    });
                    true
                }
            };

        let mut panel = v_flex()
            .id(self.id)
            .occlude()
            .w(px(self.width))
            .py(px(4.))
            .bg(color(tokens.bg))
            .border_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT))
            .text_color(color(tokens.fg))
            .key_context(format!("{MENU} {LIST}").as_str())
            .when(filter.is_none(), |panel| panel.track_focus(&focus))
            .on_action({
                let move_to = move_to.clone();
                move |_: &Up, _, cx| move_to(false, cx)
            })
            .on_action({
                let move_to = move_to.clone();
                move |_: &Down, _, cx| move_to(true, cx)
            })
            .on_action({
                let to_edge = to_edge.clone();
                move |_: &First, _, cx| to_edge(true, cx)
            })
            .on_action(move |_: &Last, _, cx| to_edge(false, cx))
            .on_action(move |_: &Choose, window, cx| choose(window, cx))
            .on_action(move |_: &Close, window, cx| close(window, cx))
            .on_action(move |_: &OpenSub, window, cx| open_sub(window, cx))
            .when(self.nested, |panel| {
                let on_close = on_close.clone();
                panel.on_action(move |_: &CloseSub, window, cx| on_close(window, cx))
            })
            .on_mouse_down_out({
                let on_close = on_close.clone();
                move |event: &MouseDownEvent, window, cx| {
                    let in_sub = sub_bounds
                        .as_ref()
                        .and_then(|bounds| bounds.get())
                        .is_some_and(|bounds| bounds.contains(&event.position));
                    if !in_sub {
                        on_close(window, cx);
                    }
                }
            })
            .child(
                canvas(move |at, _, _| bounds.set(Some(at)), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .test_support();
        if filter.is_some() {
            // The field's own ↑ ↓ do nothing on one line; here they move in the menu.
            panel = panel
                .capture_action({
                    let move_to = move_to.clone();
                    move |_: &MoveUp, _, cx| {
                        move_to(false, cx);
                        cx.stop_propagation();
                    }
                })
                .capture_action(move |_: &MoveDown, _, cx| {
                    move_to(true, cx);
                    cx.stop_propagation();
                });
        } else {
            panel = panel.on_key_down(move |event, _, cx| {
                if typed(event, cx) {
                    cx.stop_propagation();
                }
            });
        }
        if let Some(heading) = self.heading {
            panel = panel.child(
                div()
                    .px(px(12.))
                    .pt(px(4.))
                    .pb(px(2.))
                    .text_size(px(TEXT_XS))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color(tokens.fg2))
                    .child(heading.to_uppercase()),
            );
        }
        if let Some(filter) = &filter {
            panel = panel.child(
                div()
                    .mt(px(-4.))
                    .mb(px(4.))
                    .pt(px(4.))
                    .px(px(6.))
                    .pb(px(6.))
                    .border_b_1()
                    .border_color(color(tokens.line))
                    .child(super::input::search(filter, "menu-filter", Size::Small, cx)),
            );
        }
        if empty {
            let text = match &self.nothing {
                Some(nothing) => nothing(&query),
                None => SharedString::from(rust_i18n::t!("menu.no_match", text = query)),
            };
            panel = panel.child(
                div()
                    .id("menu-nothing")
                    .test_support()
                    .aria_label(text.clone())
                    .py(px(6.))
                    .px(px(12.))
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.fg2))
                    .child(text),
            );
        }
        let sub_open = self.state.read(cx).sub.is_some();
        let any_rows = !shown.is_empty();
        let mut rows = v_flex()
            .id("menu-rows")
            .max_h(match self.full {
                true => window.viewport_size().height - px(2. * MARGIN + FRAME),
                false => px(MAX_ROWS_HEIGHT),
            })
            .overflow_y_scroll()
            .track_scroll(&scroll);
        for (ix, (item, found)) in shown.into_iter().enumerate() {
            if rules[ix] {
                rows = rows.child(
                    div()
                        .my(px(4.))
                        .border_t_1()
                        .border_color(color(tokens.line)),
                );
            }
            if let Some(section) = &sections[ix] {
                rows = rows.child(
                    div()
                        .px(px(12.))
                        .pt(px(6.))
                        .pb(px(2.))
                        .text_size(px(TEXT_XS))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color(tokens.fg2))
                        .child(section.clone()),
                );
            }
            let on = highlight == Some(ix);
            rows = rows.child(row(
                item,
                found,
                RowLook {
                    on,
                    checks,
                    icons,
                    sub_open,
                },
                self.state.clone(),
                ix,
                on_close.clone(),
                cx,
            ));
        }
        let panel = panel.child(rows);
        match self.foot {
            None => panel,
            Some((id, text)) => panel
                .when(any_rows, |panel| {
                    panel.child(
                        div()
                            .my(px(4.))
                            .border_t_1()
                            .border_color(color(tokens.line)),
                    )
                })
                .child(
                    div()
                        .id(id)
                        .test_support()
                        .aria_label(text.clone())
                        .px(px(12.))
                        .pb(px(4.))
                        .text_size(px(TEXT_SM))
                        .text_color(color(tokens.fg2))
                        .child(text),
                ),
        }
    }
}

#[derive(Clone, Copy)]
struct RowLook {
    on: bool,
    checks: bool,
    /// Some row has an icon: the others keep its room, so the labels line up.
    icons: bool,
    /// An item of the menu opened its own: the pointer on another row closes it.
    sub_open: bool,
}

fn row(
    item: MenuItem,
    found: std::ops::Range<usize>,
    look: RowLook,
    state: Entity<MenuState>,
    ix: usize,
    on_close: Handler,
    cx: &App,
) -> BaseButton {
    let tokens = tokens(cx);
    let (fg, soft) = if look.on {
        (tokens.accent_fg, tokens.accent_fg)
    } else if item.danger {
        (tokens.err, tokens.err)
    } else {
        (tokens.fg, tokens.fg2)
    };
    let label: AnyElement = if found.is_empty() {
        div()
            .min_w_0()
            .truncate()
            .child(item.label.clone())
            .into_any_element()
    } else {
        let mark = HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: None,
                wavy: false,
            }),
            ..Default::default()
        };
        div()
            .min_w_0()
            .truncate()
            .child(StyledText::new(item.label.clone()).with_highlights([(found, mark)]))
            .into_any_element()
    };
    let two = item.detail.is_some();
    // VoiceOver reads what is on the right too, such as a connection's folder.
    let described = item.detail.clone().or_else(|| item.trail.clone());
    let fills = two && item.end.is_some();
    let (end, beside) = match two {
        true => (None, item.end),
        false => (item.end, None),
    };
    let label = match item.detail {
        None => label,
        Some(detail) => v_flex()
            .min_w_0()
            .gap(px(1.))
            // What is on the right takes no room from the second line.
            .when(fills, |lines| lines.flex_1())
            .child(match beside {
                None => label,
                Some(end) => h_flex()
                    .gap(px(8.))
                    .justify_between()
                    .child(label)
                    .child(div().flex_none().child(end))
                    .into_any_element(),
            })
            .child(
                div()
                    .text_size(px(TEXT_SM))
                    .text_color(color(soft))
                    .child(detail),
            )
            .into_any_element(),
    };
    let disabled = item.disabled;
    let on_choose = item.on_choose.clone();
    let opens = item.opens;
    let open = item.sub.is_some();
    let hover_choose = on_choose.clone().filter(|_| opens && !open);
    // A button, so the row tells it is off; the menu keeps the focus.
    BaseButton::new(item.id)
        .focusable(false)
        .disabled(disabled)
        .accessibility_label(item.label.clone())
        .w_full()
        .flex_none()
        .justify_start()
        // A button sets its text box to the font size; a two-line row needs the text's own.
        .line_height(phi())
        .when(two, |row| row.items_start().min_h(px(HIT)).py(px(5.)))
        .when(!two, |row| row.items_center().h(px(HIT)))
        .px(px(12.))
        .gap(px(8.))
        .text_color(color(fg))
        .when(look.on, |row| row.bg(color(tokens.accent)))
        .when(disabled, |row| row.opacity(0.45))
        .when(item.italic, |row| row.italic())
        .when(item.strong, |row| row.font_weight(FontWeight::SEMIBOLD))
        .when_some(item.checked, |row, checked| row.aria_selected(checked))
        .when_some(described, |row, detail| row.aria_description(detail))
        .when(!disabled, |row| {
            let state = state.clone();
            row.on_mouse_move(move |_, window, cx| {
                state.update(cx, |state, cx| state.set_highlight(Some(ix), cx));
                if let Some(handler) = &hover_choose {
                    handler(window, cx);
                } else if look.sub_open && !opens {
                    close_sub(&state, window, cx);
                }
            })
        })
        .on_click(move |_, window, cx| {
            if opens {
                state.update(cx, |state, cx| state.set_highlight(Some(ix), cx));
            } else {
                on_close(window, cx);
            }
            if let Some(handler) = &on_choose {
                handler(window, cx);
            }
        })
        .when(look.checks, |row| {
            row.child(
                div()
                    .w(px(14.))
                    .flex_none()
                    .when(two, |this| this.mt(px(1.)))
                    .when(item.checked == Some(true), |this| {
                        this.child(Icon::new(IconName::Check).size(px(ICON_SM)))
                    }),
            )
        })
        .when_some(item.icon, |row, icon| {
            row.child(
                Icon::new(icon)
                    .size(px(ICON))
                    .flex_none()
                    .text_color(color(soft)),
            )
        })
        .when(item.icon.is_none() && look.icons, |row| {
            row.child(div().w(px(ICON)).flex_none())
        })
        .when_some(item.lead, |row, lead| {
            row.child(
                div()
                    .flex_none()
                    .when(two, |this| this.mt(px(6.)))
                    .child(lead),
            )
        })
        .child(label)
        .when(!fills, |row| row.child(div().flex_1()))
        .when_some(item.trail, |row, trail| {
            row.child(
                div()
                    .flex_none()
                    .text_size(px(TEXT_SM))
                    .text_color(color(soft))
                    .child(trail),
            )
        })
        .when_some(end, |row, end| row.child(div().flex_none().child(end)))
        .when_some(item.keys, |row, keys| {
            row.child(
                div()
                    .flex_none()
                    .text_size(px(TEXT_XS))
                    .text_color(color(soft))
                    .child(keys),
            )
        })
        .when(opens, |row| {
            row.child(
                Icon::new(IconName::ChevronRight)
                    .size(px(ICON))
                    .flex_none()
                    .text_color(color(soft)),
            )
        })
        .when_some(item.sub, |row, sub| {
            // Past the panel's edge, over its border and padding.
            row.relative().child(
                div().absolute().left_full().top(px(-5.)).child(
                    deferred(anchored().snap_to_window_with_margin(px(MARGIN)).child(sub))
                        .with_priority(3),
                ),
            )
        })
}

/// A menu over its picker, for a picker at the foot of the window: the status bar's.
pub fn above(menu: impl IntoElement) -> Div {
    div().absolute().bottom_full().left_0().child(
        deferred(
            anchored()
                .anchor(Anchor::BottomLeft)
                .snap_to_window_with_margin(px(MARGIN))
                .child(div().mb(px(4.)).child(menu)),
        )
        .with_priority(2),
    )
}

/// A menu under its picker, lined up with its left edge (or its right one).
pub fn below(menu: impl IntoElement, right: bool) -> Div {
    let at = div().absolute().top_full();
    let at = if right { at.right_0() } else { at.left_0() };
    at.child(
        deferred(
            anchored()
                .when(right, |anchored| anchored.anchor(Anchor::TopRight))
                .snap_to_window_with_margin(px(MARGIN))
                .child(div().mt(px(4.)).child(menu)),
        )
        .with_priority(2),
    )
}

/// A menu under its name in the menu row, past the 1 px line of the row, lined up with the left
/// edge of the name.
pub fn under(menu: impl IntoElement) -> Div {
    div().absolute().top_full().left_0().child(
        deferred(
            anchored()
                .snap_to_window_with_margin(px(MARGIN))
                .child(div().mt(px(1.)).child(menu)),
        )
        .with_priority(2),
    )
}

/// A menu at the pointer, for a right click.
pub fn at(position: Point<Pixels>, menu: impl IntoElement) -> impl IntoElement {
    deferred(
        anchored()
            .position(position)
            .snap_to_window_with_margin(px(MARGIN))
            .child(menu),
    )
    .with_priority(1)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui_kit::SharedString;

    use super::{MenuItem, Typing, edge, starting_with, step};

    #[test]
    fn the_keys_pass_over_the_rows_that_are_off() {
        let enabled = [true, false, true, true];
        assert_eq!(step(&enabled, None, true), Some(0));
        assert_eq!(step(&enabled, Some(0), true), Some(2));
        assert_eq!(step(&enabled, Some(3), true), Some(3), "the last row stays");
        assert_eq!(step(&enabled, Some(2), false), Some(0));
        assert_eq!(step(&enabled, None, false), Some(3));
        assert_eq!(
            step(&enabled, Some(0), false),
            Some(0),
            "the first row stays"
        );
        assert_eq!(edge(&enabled, true), Some(0));
        assert_eq!(edge(&[false, true, false], false), Some(1));
        assert_eq!(step(&[], None, true), None);
    }

    #[test]
    fn typed_letters_find_the_first_row_that_starts_with_them() {
        let labels: Vec<(SharedString, bool)> = [
            ("None", true),
            ("Production", true),
            ("Staging", false),
            ("Stock", true),
            ("Development", true),
        ]
        .into_iter()
        .map(|(label, on)| (label.into(), on))
        .collect();
        assert_eq!(starting_with(&labels, "st"), Some(3), "Staging is off");
        assert_eq!(starting_with(&labels, "d"), Some(4));
        assert_eq!(starting_with(&labels, "x"), None);
    }

    #[test]
    fn letters_typed_close_together_make_one_prefix() {
        let mut typed = Typing::default();
        let start = Instant::now();
        assert_eq!(typed.letter("S", start), "s");
        assert_eq!(typed.letter("t", start + Duration::from_millis(300)), "st");
        assert_eq!(
            typed.letter("d", start + Duration::from_millis(1600)),
            "d",
            "a pause starts again"
        );
    }

    #[test]
    fn a_filter_marks_the_letters_found() {
        let item = MenuItem::new("pick", "billing-orders");
        assert_eq!(item.matches("ord"), Some(8..11));
        assert_eq!(item.matches(""), Some(0..0));
        assert_eq!(item.matches("zz"), None);
        assert_eq!(MenuItem::new("pick", "Orders").matches("ord"), Some(0..3));
    }

    /// The picker finds a connection by its folders too, marking none of its letters.
    #[test]
    fn a_filter_also_finds_the_words_beside_the_label() {
        let item = MenuItem::new("pick", "shop-dev").also("Acme › Shop");
        assert_eq!(item.matches("acme"), Some(0..0));
        assert_eq!(item.matches("shop"), Some(0..4), "the label first");
        assert_eq!(item.matches("blog"), None);
        assert_eq!(MenuItem::new("pick", "shop-dev").matches("acme"), None);
    }
}
