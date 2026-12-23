//! The segmented control: one of a few choices, 28 high with each choice 24. It is one stop of
//! `Tab`, and ← → move the choice, so its ring goes around the whole. A choice can be off on its
//! own, with a tooltip that says why; ← → pass over it.

use std::rc::Rc;

use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::button::focus_ring;
use super::tooltip::{Tooltip, around};
use super::{NextChoice, PreviousChoice, SEGMENTS, child_id, keyed_focus, ring_shown};
use crate::theme::{HIT, HIT_LG, color, tokens};

type OnChange = Rc<dyn Fn(usize, &mut Window, &mut App)>;

#[derive(IntoElement)]
pub struct Segmented {
    id: ElementId,
    /// With why the choice is off, if it is.
    choices: Vec<(ElementId, SharedString, Option<SharedString>)>,
    selected: usize,
    disabled: bool,
    behind: u32,
    on_change: OnChange,
}

impl Segmented {
    /// `behind` is the color around the control, for the gap of its focus ring.
    pub fn new(
        id: impl Into<ElementId>,
        selected: usize,
        behind: u32,
        on_change: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            choices: Vec::new(),
            selected,
            disabled: false,
            behind,
            on_change: Rc::new(on_change),
        }
    }

    pub fn choice(mut self, id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        self.choices.push((id.into(), label.into(), None));
        self
    }

    /// A choice that is off when `off` says why.
    pub fn choice_off(
        mut self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        off: Option<SharedString>,
    ) -> Self {
        self.choices.push((id.into(), label.into(), off));
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for Segmented {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = tokens(cx);
        let focus = keyed_focus(&self.id, window, cx).tab_stop(!self.disabled);
        let ring = ring_shown(&focus, window);
        let on: Vec<bool> = self
            .choices
            .iter()
            .map(|(_, _, off)| off.is_none())
            .collect();
        let selected = self.selected;
        let previous = (0..self.selected).rev().find(|ix| on[*ix]);
        let next = (self.selected + 1..on.len()).find(|ix| on[*ix]);
        let disabled = self.disabled;
        let change = self.on_change.clone();
        h_flex()
            .id(self.id)
            .key_context(SEGMENTS)
            .track_focus(&focus)
            .when(!disabled, |this| {
                let previous_change = change.clone();
                let next_change = change.clone();
                this.on_action(move |_: &PreviousChoice, window, cx| {
                    if let Some(ix) = previous {
                        previous_change(ix, window, cx);
                    }
                })
                .on_action(move |_: &NextChoice, window, cx| {
                    if let Some(ix) = next {
                        next_change(ix, window, cx);
                    }
                })
            })
            .self_start()
            .flex_none()
            .h(px(HIT_LG))
            .p(px(2.))
            .gap(px(2.))
            .bg(color(tokens.chrome))
            .when(ring, |this| this.shadow(focus_ring(self.behind, tokens)))
            .when(disabled, |this| this.opacity(0.45))
            .children(
                self.choices
                    .into_iter()
                    .enumerate()
                    .map(|(ix, (id, label, off))| {
                        let on = ix == selected;
                        let change = change.clone();
                        let tip = child_id(&id, "tip");
                        let tooltip = ElementId::Name(format!("{id}-tooltip").into());
                        let button = BaseButton::new(id)
                            .focusable(false)
                            .disabled(disabled || off.is_some())
                            .when(off.is_some() && !disabled, |button| button.opacity(0.45))
                            .selected(on)
                            .aria_selected(on)
                            .accessibility_label(label.clone())
                            .h(px(HIT))
                            .px(px(10.))
                            .border_1()
                            .font_weight(FontWeight::MEDIUM)
                            .when(on, |button| {
                                button
                                    .bg(color(tokens.bg))
                                    .border_color(color(tokens.line))
                                    .text_color(color(tokens.fg))
                            })
                            .when(!on, |button| {
                                button
                                    .border_color(transparent_black())
                                    .text_color(color(tokens.fg2))
                                    .hover(|style| style.text_color(color(tokens.fg)))
                            })
                            .on_click(move |_, window, cx| change(ix, window, cx))
                            .child(label);
                        match off {
                            Some(why) => around(tip, button, Tooltip::new(tooltip, why))
                                .test_support()
                                .into_any_element(),
                            None => button.into_any_element(),
                        }
                    }),
            )
    }
}
