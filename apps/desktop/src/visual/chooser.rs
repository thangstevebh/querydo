//! A list to pick a table or a column from, with a field to search. A menu draws every row it
//! holds; ten tables of fifty columns, or a schema of a thousand tables, need a list that draws
//! only the rows in sight. ↑ ↓ move, `Enter` picks, `Esc` clears the search, then closes.

use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::input::{InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{HIT, ICON, TEXT, TEXT_SM, TEXT_XS, code_font, color, tokens};
use crate::ui::{self, Choose, Close, LIST, MENU, Size};

/// Rows in sight; more of them scroll.
const MOST_ROWS: usize = 14;

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Heading(SharedString),
    Item(Item),
    /// What stands where items would: still reading, nothing there.
    Note(SharedString),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Names the row for tests and VoiceOver.
    pub id: SharedString,
    pub label: SharedString,
    pub trail: SharedString,
    pub icon: Option<IconName>,
    /// A column: its name is in the code font.
    pub code: bool,
    pub checked: bool,
    /// Shown but not picked: `trail` says why.
    pub off: bool,
}

pub enum ChooserEvent {
    /// The index of the item among the rows given.
    Chosen(usize),
    Closed,
}

/// What a chooser is called and says.
pub struct Look {
    pub id: &'static str,
    pub title: Option<SharedString>,
    pub search: SharedString,
    pub nothing: fn(&str) -> SharedString,
    pub width: f32,
}

pub struct Chooser {
    look: Look,
    rows: Vec<Row>,
    /// The rows the search leaves.
    shown: Vec<usize>,
    /// Among `shown`.
    at: Option<usize>,
    search: Entity<InputState>,
    scroll: UniformListScrollHandle,
    previous: Option<FocusHandle>,
    _search: Subscription,
}

impl EventEmitter<ChooserEvent> for Chooser {}

/// The rows that match `search`, each heading only over rows of its own. A row matches by its
/// name or by what is on its right.
fn matching(rows: &[Row], search: &str) -> Vec<usize> {
    let search = search.trim().to_lowercase();
    let mut shown: Vec<usize> = Vec::new();
    let mut heading = None;
    for (ix, row) in rows.iter().enumerate() {
        match row {
            Row::Heading(_) => heading = Some(ix),
            Row::Note(_) if search.is_empty() => {
                shown.extend(heading.take());
                shown.push(ix);
            }
            Row::Note(_) => {}
            Row::Item(item) => {
                if item.label.to_lowercase().contains(&search)
                    || item.trail.to_lowercase().contains(&search)
                {
                    shown.extend(heading.take());
                    shown.push(ix);
                }
            }
        }
    }
    shown
}

impl Chooser {
    /// Opens with the keys in its search field.
    pub fn new(look: Look, rows: Vec<Row>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let previous = window.focused(cx);
        let placeholder = look.search.clone();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let typed =
            cx.subscribe_in(
                &search,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => this.find(cx),
                    InputEvent::PressEnter { .. } => this.choose(cx),
                    InputEvent::Focus | InputEvent::Blur => {}
                },
            );
        search.update(cx, |search, cx| search.focus(window, cx));
        let mut this = Self {
            look,
            rows: Vec::new(),
            shown: Vec::new(),
            at: None,
            search,
            scroll: UniformListScrollHandle::new(),
            previous,
            _search: typed,
        };
        this.set_rows(rows, cx);
        this
    }

    /// The same list with other rows: they came while it was open. The row picked stays.
    pub fn set_rows(&mut self, rows: Vec<Row>, cx: &mut Context<Self>) {
        if rows == self.rows {
            return;
        }
        let picked = self.picked().map(|item| item.id.clone());
        self.rows = rows;
        self.shown = matching(&self.rows, &self.search.read(cx).value());
        let is = |test: &dyn Fn(&Item) -> bool| {
            self.shown
                .iter()
                .position(|ix| matches!(&self.rows[*ix], Row::Item(item) if test(item)))
        };
        self.at = picked
            .and_then(|picked| is(&|item| item.id == picked))
            .or_else(|| is(&|item| item.checked))
            .or_else(|| is(&|_| true));
        if let Some(at) = self.at {
            self.scroll.scroll_to_item(at, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Gives the keys back to where they were.
    pub fn restore_focus(&self, window: &mut Window, cx: &mut App) {
        if let Some(previous) = &self.previous {
            window.focus(previous, cx);
        }
    }

    /// The names in sight, headings and notes among them.
    pub fn listed(&self) -> Vec<SharedString> {
        self.shown
            .iter()
            .map(|ix| match &self.rows[*ix] {
                Row::Heading(text) | Row::Note(text) => text.clone(),
                Row::Item(item) => item.label.clone(),
            })
            .collect()
    }

    fn picked(&self) -> Option<&Item> {
        match &self.rows[*self.shown.get(self.at?)?] {
            Row::Item(item) => Some(item),
            Row::Heading(_) | Row::Note(_) => None,
        }
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        self.shown = matching(&self.rows, &self.search.read(cx).value());
        self.at = self.next(None, true);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn next(&self, from: Option<usize>, down: bool) -> Option<usize> {
        let is_item =
            |at: &usize| matches!(&self.rows[self.shown[*at]], Row::Item(item) if !item.off);
        match (from, down) {
            (None, _) => (0..self.shown.len()).find(is_item),
            (Some(from), true) => (from + 1..self.shown.len()).find(is_item).or(Some(from)),
            (Some(from), false) => (0..from).rev().find(is_item).or(Some(from)),
        }
    }

    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        self.at = self.next(self.at, down);
        if let Some(at) = self.at {
            // The heading over the first row comes into sight with it.
            let top = at
                .checked_sub(1)
                .filter(|above| !down && matches!(self.rows[self.shown[*above]], Row::Heading(_)));
            self.scroll
                .scroll_to_item(top.unwrap_or(at), ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn choose(&mut self, cx: &mut Context<Self>) {
        if let Some(ix) = self.at.and_then(|at| self.shown.get(at))
            && matches!(&self.rows[*ix], Row::Item(item) if !item.off)
        {
            cx.emit(ChooserEvent::Chosen(*ix));
        }
    }

    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.read(cx).value().is_empty() {
            cx.emit(ChooserEvent::Closed);
            return;
        }
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.find(cx);
    }

    fn draw(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let tokens = tokens(cx);
        range
            .filter_map(|at| {
                let ix = *self.shown.get(at)?;
                Some(match &self.rows[ix] {
                    Row::Heading(text) => h_flex()
                        .id(("chooser-heading", ix))
                        .test_support()
                        .aria_label(text.clone())
                        .h(px(HIT))
                        .px(px(12.))
                        .text_size(px(TEXT_XS))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color(tokens.fg2))
                        .child(text.clone())
                        .into_any_element(),
                    Row::Note(text) => h_flex()
                        .id(("chooser-note", ix))
                        .test_support()
                        .aria_label(text.clone())
                        .h(px(HIT))
                        .px(px(12.))
                        .text_size(px(TEXT_SM))
                        .text_color(color(tokens.fg2))
                        .child(div().min_w_0().truncate().child(text.clone()))
                        .into_any_element(),
                    Row::Item(item) => self.item(ix, at, item, cx),
                })
            })
            .collect()
    }

    fn item(&self, ix: usize, at: usize, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let on = self.at == Some(at) && !item.off;
        let (fg, soft) = if on {
            (tokens.accent_fg, tokens.accent_fg)
        } else if item.off {
            (tokens.fg2, tokens.fg2)
        } else {
            (tokens.fg, tokens.fg2)
        };
        let off = item.off;
        BaseButton::new(item.id.clone())
            .focusable(false)
            .accessibility_label(item.label.clone())
            .aria_description(item.trail.clone())
            .aria_selected(on)
            .w_full()
            .h(px(HIT))
            .px(px(12.))
            .gap(px(8.))
            .justify_start()
            .text_size(px(TEXT))
            .text_color(color(fg))
            .when(on, |row| row.bg(color(tokens.accent)))
            .disabled(off)
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.at != Some(at) && !off {
                    this.at = Some(at);
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |_, _, _, cx| {
                if !off {
                    cx.emit(ChooserEvent::Chosen(ix));
                }
            }))
            .when_some(item.icon, |row, icon| {
                row.child(
                    Icon::new(icon)
                        .size(px(ICON))
                        .flex_none()
                        .text_color(color(soft)),
                )
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(item.code, |name| {
                        name.font_family(code_font(cx)).text_size(px(TEXT_SM))
                    })
                    .child(item.label.clone()),
            )
            .child(div().flex_1())
            .child(
                // The name keeps its room; a key of several columns gives way.
                div()
                    .min_w_0()
                    .flex_shrink(1000.)
                    .truncate()
                    .when(!off, |trail| trail.font_family(code_font(cx)))
                    .text_size(px(TEXT_XS))
                    .text_color(color(soft))
                    .child(item.trail.clone()),
            )
            .into_any_element()
    }
}

impl Focusable for Chooser {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

impl Render for Chooser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let typed = self.search.read(cx).value();
        let nothing = (self.shown.is_empty() && !typed.trim().is_empty())
            .then(|| (self.look.nothing)(typed.trim()));
        let height = self.shown.len().min(MOST_ROWS) as f32 * HIT;
        let list = uniform_list(
            "chooser-rows",
            self.shown.len(),
            cx.processor(|this, range, _, cx| this.draw(range, cx)),
        )
        .track_scroll(&self.scroll)
        .size_full();
        v_flex()
            .id(self.look.id)
            .test_support()
            .key_context(format!("{MENU} {LIST}").as_str())
            .occlude()
            .w(px(self.look.width))
            .bg(color(tokens.bg))
            .border_1()
            .border_color(color(tokens.edge))
            .font_family(cx.theme().font_family.clone())
            .font_weight(FontWeight::NORMAL)
            .text_size(px(TEXT))
            .text_color(color(tokens.fg))
            .on_action(cx.listener(|this, _: &Choose, _, cx| this.choose(cx)))
            .on_action(cx.listener(|this, _: &Close, window, cx| this.escape(window, cx)))
            // The field's own ↑ ↓ do nothing on one line; here they move in the list.
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                this.step(false, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                this.step(true, cx);
                cx.stop_propagation();
            }))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(ChooserEvent::Closed)))
            .when_some(self.look.title.clone(), |panel, title| {
                panel.child(
                    h_flex()
                        .h(px(28.))
                        .px(px(12.))
                        .bg(color(tokens.panel))
                        .border_b_1()
                        .border_color(color(tokens.line))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
            })
            .child(div().p(px(8.)).pb(px(4.)).child(ui::input::search(
                &self.search,
                "chooser-search",
                Size::Small,
                cx,
            )))
            .children(nothing.map(|text| {
                div()
                    .id("chooser-nothing")
                    .test_support()
                    .aria_label(text.clone())
                    .px(px(12.))
                    .py(px(6.))
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.fg2))
                    .child(text)
            }))
            .child(
                div()
                    .relative()
                    .h(px(height))
                    .mb(px(4.))
                    .child(list)
                    .vertical_scrollbar(&self.scroll),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Item, Row, matching};

    fn item(label: &str, trail: &str) -> Row {
        Row::Item(Item {
            id: label.to_owned().into(),
            label: label.to_owned().into(),
            trail: trail.to_owned().into(),
            icon: None,
            code: false,
            checked: false,
            off: false,
        })
    }

    #[test]
    fn a_heading_shows_only_over_rows_of_its_own() {
        let rows = [
            Row::Heading("Linked".into()),
            item("payments", "payments.order_id → o.id"),
            item("addresses", "c.address_id → addresses.id"),
            Row::Heading("Other".into()),
            item("orders", ""),
        ];
        assert_eq!(matching(&rows, ""), [0, 1, 2, 3, 4]);
        assert_eq!(matching(&rows, " PAY "), [0, 1]);
        assert_eq!(matching(&rows, "order"), [0, 1, 3, 4], "by the key too");
        assert!(matching(&rows, "nothing").is_empty());
    }

    #[test]
    fn a_note_stands_for_rows_until_something_is_typed() {
        let rows = [
            Row::Heading("Other".into()),
            Row::Note("Reading the tables…".into()),
        ];
        assert_eq!(matching(&rows, ""), [0, 1]);
        assert!(matching(&rows, "read").is_empty());
    }
}
