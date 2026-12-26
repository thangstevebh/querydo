//! Lists of rows to choose from: the pages of Settings, Environments, History, Keyboard Shortcuts.
//! A row is 24 high with 10 px of margin; the chosen one is `sel-strong`, the one under the pointer
//! `hover`. ↑ ↓ Home End move the choice; the ring of the keys goes around the whole list.

use std::rc::Rc;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::button::focus_ring;
use super::{Down, First, LIST, Last, Up};
use crate::theme::{HIT, TEXT_XS, color, tokens};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Up,
    Down,
    First,
    Last,
}

impl Step {
    /// Where the choice goes from `current` in a list of `len` rows.
    pub fn from(self, current: Option<usize>, len: usize) -> Option<usize> {
        let last = len.checked_sub(1)?;
        Some(match (self, current) {
            (Step::First, _) | (Step::Down, None) => 0,
            (Step::Last, _) | (Step::Up, None) => last,
            (Step::Up, Some(at)) => at.saturating_sub(1).min(last),
            (Step::Down, Some(at)) => (at + 1).min(last),
        })
    }
}

/// A row of one line.
pub fn row(id: impl Into<ElementId>, selected: bool, cx: &App) -> Stateful<Div> {
    let tokens = tokens(cx);
    h_flex()
        .id(id)
        .h(px(HIT))
        .flex_none()
        .px(px(10.))
        .gap(px(8.))
        .when(selected, |row| row.bg(color(tokens.sel_strong)))
        .when(!selected, |row| {
            row.hover(|style| style.bg(color(tokens.hover)))
        })
}

/// A row of several lines, as History's: a line of facts, then the statement.
pub fn tall_row(id: impl Into<ElementId>, selected: bool, cx: &App) -> Stateful<Div> {
    let tokens = tokens(cx);
    v_flex()
        .id(id)
        .w_full()
        .pt(px(7.))
        .pb(px(8.))
        .px(px(10.))
        .border_b_1()
        .border_color(color(tokens.grid))
        .when(selected, |row| row.bg(color(tokens.sel_strong)))
        .when(!selected, |row| {
            row.hover(|style| style.bg(color(tokens.hover)))
        })
}

/// The head of a group of rows: 24 high, 11 px semibold on `panel`.
pub fn group(id: impl Into<ElementId>, text: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    let tokens = tokens(cx);
    let text = text.into();
    h_flex()
        .id(id)
        .h(px(HIT))
        .flex_none()
        .px(px(10.))
        .bg(color(tokens.panel))
        .border_b_1()
        .border_color(color(tokens.grid))
        .text_size(px(TEXT_XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color(tokens.fg2))
        .child(text)
}

/// The next row whose name starts with `letter`, after `current` and round to the top, as a
/// list of macOS.
pub fn starting_with(
    labels: &[SharedString],
    current: Option<usize>,
    letter: &str,
) -> Option<usize> {
    let letter = letter.to_lowercase();
    let start = current.map_or(0, |at| at + 1);
    (0..labels.len())
        .map(|offset| (start + offset) % labels.len())
        .find(|&ix| labels[ix].to_lowercase().starts_with(&letter))
}

/// A list that the keys move in: a stop of `Tab` with `focus`; ↑ ↓ Home End and a typed letter
/// choose a row of `labels`, through `on_select`. `behind` is the color around the list, for the
/// gap of its ring.
pub fn keys<E>(
    list: E,
    focus: &FocusHandle,
    behind: u32,
    labels: Vec<SharedString>,
    current: Option<usize>,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> E
where
    E: InteractiveElement + Styled,
{
    let ring = focus_ring(behind, tokens(cx));
    let on_select = Rc::new(on_select);
    let len = labels.len();
    let step = |step: Step| {
        let on_select = on_select.clone();
        move |window: &mut Window, cx: &mut App| {
            if let Some(ix) = step.from(current, len)
                && Some(ix) != current
            {
                on_select(ix, window, cx);
            }
        }
    };
    let (up, down, first, last) = (
        step(Step::Up),
        step(Step::Down),
        step(Step::First),
        step(Step::Last),
    );
    list.key_context(LIST)
        .track_focus(&focus.clone().tab_stop(true))
        .on_action(move |_: &Up, window, cx| up(window, cx))
        .on_action(move |_: &Down, window, cx| down(window, cx))
        .on_action(move |_: &First, window, cx| first(window, cx))
        .on_action(move |_: &Last, window, cx| last(window, cx))
        .on_key_down(move |event, window, cx| {
            let keystroke = &event.keystroke;
            let modifiers = keystroke.modifiers;
            if modifiers.platform || modifiers.control || modifiers.alt {
                return;
            }
            let Some(letter) = keystroke
                .key_char
                .as_deref()
                .filter(|text| !text.is_empty() && text.chars().all(char::is_alphanumeric))
            else {
                return;
            };
            if let Some(ix) = starting_with(&labels, current, letter) {
                cx.stop_propagation();
                if Some(ix) != current {
                    on_select(ix, window, cx);
                }
            }
        })
        .focus_visible(move |style| style.shadow(ring.clone()))
}

#[cfg(test)]
mod tests {
    use gpui_kit::SharedString;

    use super::{Step, starting_with};

    #[test]
    fn the_keys_stop_at_the_ends() {
        assert_eq!(Step::Down.from(None, 3), Some(0));
        assert_eq!(Step::Down.from(Some(1), 3), Some(2));
        assert_eq!(Step::Down.from(Some(2), 3), Some(2));
        assert_eq!(Step::Up.from(Some(0), 3), Some(0));
        assert_eq!(Step::Up.from(None, 3), Some(2));
        assert_eq!(Step::First.from(Some(2), 3), Some(0));
        assert_eq!(Step::Last.from(Some(0), 3), Some(2));
        assert_eq!(Step::Down.from(Some(9), 3), Some(2), "a row gone since");
        assert_eq!(Step::Down.from(None, 0), None);
    }

    #[test]
    fn a_letter_goes_to_the_next_row_that_starts_with_it() {
        let labels: Vec<SharedString> = ["Production", "Staging", "Sandbox", "Archive"]
            .map(SharedString::from)
            .into();
        assert_eq!(starting_with(&labels, None, "s"), Some(1));
        assert_eq!(starting_with(&labels, Some(1), "S"), Some(2));
        assert_eq!(
            starting_with(&labels, Some(2), "s"),
            Some(1),
            "round to the top"
        );
        assert_eq!(starting_with(&labels, Some(0), "x"), None);
        assert_eq!(starting_with(&[], None, "a"), None);
    }
}
