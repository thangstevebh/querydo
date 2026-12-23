//! The checkbox and the switch. Both take the focus from `Tab` and turn with `Space`; the whole row
//! is the click target, 24 high. The focus ring goes around the box or the track.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::button::focus_ring;
use super::{keyed_focus, ring_shown};
use crate::theme::{HIT, Tokens, color, tokens};

type OnToggle = Rc<dyn Fn(&mut Window, &mut App)>;

pub fn toggled(on: bool) -> accesskit::Toggled {
    if on {
        accesskit::Toggled::True
    } else {
        accesskit::Toggled::False
    }
}

#[derive(IntoElement)]
pub struct Checkbox {
    id: ElementId,
    label: SharedString,
    on: bool,
    disabled: bool,
    behind: u32,
    on_toggle: OnToggle,
}

impl Checkbox {
    /// `behind` is the color around the box, for the gap of its focus ring.
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        on: bool,
        behind: u32,
        on_toggle: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            on,
            disabled: false,
            behind,
            on_toggle: Rc::new(on_toggle),
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for Checkbox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = tokens(cx);
        let focus = keyed_focus(&self.id, window, cx);
        let ring = ring_shown(&focus, window);
        let on = self.on;
        let on_toggle = self.on_toggle;
        BaseButton::new(self.id)
            .track_focus(&focus)
            .disabled(self.disabled)
            .accessibility_label(self.label.clone())
            .aria_toggled(toggled(on))
            .h(px(HIT))
            .gap(px(7.))
            .justify_start()
            .text_color(color(tokens.fg))
            .when(self.disabled, |this| this.opacity(0.45))
            .on_click(move |_, window, cx| on_toggle(window, cx))
            .child(mark(on, tokens).when(ring, |this| this.shadow(focus_ring(self.behind, tokens))))
            .child(self.label)
    }
}

/// The box of a checkbox alone, for the rows of a list that the keys move in.
pub fn mark(on: bool, tokens: &Tokens) -> Div {
    div()
        .size(px(14.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(color(if on { tokens.accent } else { tokens.edge }))
        .bg(color(if on { tokens.accent } else { tokens.bg }))
        .when(on, |this| {
            this.child(
                Icon::new(IconName::Check)
                    .size(px(10.))
                    .text_color(color(tokens.accent_fg)),
            )
        })
}

/// The track and the knob of a switch, as `0xRRGGBBAA`. On, the knob takes `accent_fg`, which
/// reads on the accent in both themes.
pub(crate) fn switch_colors(on: bool, tokens: &Tokens) -> (u32, u32) {
    if on {
        (tokens.accent, tokens.accent_fg)
    } else {
        (tokens.line, 0xFFFFFFFF)
    }
}

/// Square, as every control.
#[derive(IntoElement)]
pub struct Switch {
    id: ElementId,
    label: SharedString,
    on: bool,
    disabled: bool,
    behind: u32,
    on_toggle: OnToggle,
}

impl Switch {
    /// `label` is the name a screen reader says; the field's label shows it.
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        on: bool,
        behind: u32,
        on_toggle: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            on,
            disabled: false,
            behind,
            on_toggle: Rc::new(on_toggle),
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for Switch {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = tokens(cx);
        let focus = keyed_focus(&self.id, window, cx);
        let ring = ring_shown(&focus, window);
        let on = self.on;
        let (track, knob) = switch_colors(on, tokens);
        let on_toggle = self.on_toggle;
        BaseButton::new(self.id)
            .track_focus(&focus)
            .disabled(self.disabled)
            .accessibility_label(self.label)
            .aria_toggled(toggled(on))
            .h(px(HIT))
            .flex_none()
            // Only as wide as the track: a column would stretch it, and the button centers it.
            .self_start()
            .when(self.disabled, |this| this.opacity(0.45))
            .on_click(move |_, window, cx| on_toggle(window, cx))
            .child(
                div()
                    .id("track")
                    .w(px(30.))
                    .h(px(18.))
                    .flex_none()
                    .relative()
                    .bg(color(track))
                    .when(ring, |this| this.shadow(focus_ring(self.behind, tokens)))
                    .child(
                        div()
                            .absolute()
                            .top(px(2.))
                            .left(px(if on { 14. } else { 2. }))
                            .size(px(14.))
                            .bg(color(knob))
                            .border_1()
                            .border_color(color(0x0000002E)),
                    ),
            )
    }
}
