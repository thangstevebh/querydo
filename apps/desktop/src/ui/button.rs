//! Buttons: the labeled button of dialogs and bars, and the buttons of the toolbar. A bordered
//! button keeps its border on hover and takes `panel`; pressed, it takes `chrome`.
//!
//! gpui-component sizes its buttons in rem, and the root sets the rem to the 13 px of the theme, so
//! its own sizes come out smaller than the app's: a medium button 26 high with a 13 px icon, an
//! extra-small one 16 × 16. The toolbar's buttons set the size in pixels instead.

use gpui_kit::assets::IconName;
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::dialog;
use crate::theme::{HIT, HIT_LG, ICON, ICON_SM, TEXT, TEXT_SM, Tokens, color, tokens};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Plain,
    /// The button of `Enter`, and only that one.
    Primary,
    /// A plain button with red text, for what cannot be undone: it takes a click or `Tab`.
    Danger,
}

/// A button of a dialog's footer. It takes focus from `Tab`, and `Space` presses it. `Enter`
/// stays the dialog's: GPUI runs the `Confirm` binding before the focused button sees the key.
pub fn button(
    id: &'static str,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    look: Look,
    cx: &App,
) -> BaseButton {
    styled(
        id,
        icon,
        ICON,
        label,
        look,
        dialog::footer_background(cx),
        cx,
    )
}

/// A labeled button 28 high outside a dialog's footer, on `behind`: New Connection… of an empty
/// area.
pub fn regular(
    id: &'static str,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    look: Look,
    behind: u32,
    cx: &App,
) -> BaseButton {
    styled(id, icon, ICON, label, look, behind, cx)
}

/// The same button in a thick bar (the status bar's Rollback and Commit): 24 high, 12 px text, a 14
/// px icon.
pub fn bar_button(
    id: &'static str,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    look: Look,
    cx: &App,
) -> BaseButton {
    small_button(id, icon, label, look, tokens(cx).chrome, cx)
}

/// [`bar_button`] on another background, `behind`: the gap of the focus ring takes its color.
pub fn small_button(
    id: impl Into<ElementId>,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    look: Look,
    behind: u32,
    cx: &App,
) -> BaseButton {
    styled(id, icon, ICON_SM, label, look, behind, cx)
        .h(px(HIT))
        .px(px(9.))
        .text_size(px(TEXT_SM))
}

fn styled(
    id: impl Into<ElementId>,
    icon: Option<IconName>,
    icon_size: f32,
    label: impl Into<SharedString>,
    look: Look,
    behind: u32,
    cx: &App,
) -> BaseButton {
    let tokens = tokens(cx);
    let theme = cx.theme();
    let (bg, border, fg) = match look {
        Look::Plain => (color(tokens.bg), color(tokens.edge), color(tokens.fg)),
        Look::Primary => (
            color(tokens.accent),
            color(tokens.accent),
            color(tokens.accent_fg),
        ),
        Look::Danger => (color(tokens.bg), color(tokens.edge), color(tokens.err)),
    };
    let primary = look == Look::Primary;
    let (hover, pressed) = if primary {
        (theme.primary_hover, theme.primary_active)
    } else {
        (color(tokens.panel), color(tokens.chrome))
    };
    let label = label.into();
    let ring = focus_ring(behind, tokens);
    BaseButton::new(id)
        .accessibility_label(label.clone())
        .h(px(HIT_LG))
        .px(px(12.))
        .gap(px(6.))
        .flex_none()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_color(fg)
        .text_size(px(TEXT))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        // The colored button's edge is its fill; a plain one keeps the `edge` it has at rest.
        .hover(move |style| {
            let style = style.bg(hover);
            if primary {
                style.border_color(hover)
            } else {
                style
            }
        })
        .active(move |style| {
            let style = style.bg(pressed);
            if primary {
                style.border_color(pressed)
            } else {
                style
            }
        })
        .focus_visible(move |style| style.shadow(ring.clone()))
        .when_some(icon, |button, icon| {
            button.child(Icon::new(icon).size(px(icon_size)).flex_none())
        })
        .child(label)
}

/// The focus ring: 2 px of the accent, 2 px out from the edge. A shadow is the only drawing outside
/// the box, so the gap is a first shadow in the color behind the control.
pub fn focus_ring(behind: u32, tokens: &Tokens) -> Vec<BoxShadow> {
    let ring = |token: u32, spread: f32| BoxShadow {
        color: color(token),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(spread),
        inset: false,
    };
    vec![ring(tokens.accent, 4.), ring(behind, 2.)]
}

/// A dialog button outside the footer, on the dialog's background.
pub fn on_body(button: BaseButton, cx: &App) -> BaseButton {
    let ring = focus_ring(dialog::background(cx), tokens(cx));
    button.focus_visible(move |style| style.shadow(ring.clone()))
}

/// A click leaves the focus where it was, as a pop-up button of macOS does; `Tab` still
/// reaches the button. A picker keeps `Enter` for its dialog after a choice made with the mouse;
/// a button under the editor or the grid leaves the focus there.
pub fn keeps_focus(button: BaseButton) -> BaseButton {
    button.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}

/// A button whose menu is open closes it by the press. The menu's own "press outside" would close
/// it at the press too, and the click of the release would open it again.
pub fn closes_by_press(
    button: BaseButton,
    open: bool,
    close: impl Fn(&mut Window, &mut App) + 'static,
) -> BaseButton {
    button.when(open, |button| {
        button.capture_any_mouse_down(move |event, window, cx| {
            if event.button == MouseButton::Left {
                close(window, cx);
                window.prevent_default();
                cx.stop_propagation();
            }
        })
    })
}

/// A button that can be off, dimmed while it is.
pub fn off(button: BaseButton, disabled: bool) -> BaseButton {
    button
        .disabled(disabled)
        .when(disabled, |button| button.opacity(0.45))
}

/// A button of the toolbar: 28 high, a 16 px icon before the label, the label at 13 px.
/// Without a label it is a 28 × 28 square. The icon is a child because the button sizes an
/// icon given with `icon()` to three quarters of its own size.
pub fn tool(
    id: impl Into<ElementId>,
    icon: Option<IconName>,
    label: Option<SharedString>,
) -> Button {
    let button = Button::new(id).with_size(px(HIT_LG)).h(px(HIT_LG));
    let button = match label {
        Some(_) => button.px(px(10.)),
        None => button.w(px(HIT_LG)).p_0(),
    };
    button
        .when_some(icon, |button, icon| {
            button.child(Icon::new(icon).size(px(ICON)).flex_none())
        })
        .when_some(label, |button, label| {
            button.accessibility_label(label.clone()).child(label)
        })
}

/// A borderless icon button with a 24 × 24 click target and the icon in the middle.
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: IconName,
    icon_size: f32,
    label: impl Into<SharedString>,
) -> Button {
    Button::new(id)
        .with_size(px(HIT))
        .size(px(HIT))
        .p_0()
        .accessibility_label(label)
        .child(Icon::new(icon).size(px(icon_size)).flex_none())
}

/// A borderless 28 × 28 button with a 16 px icon; `on` while what it opens shows, as the line of
/// Replace under the find bar.
pub fn square(
    id: impl Into<ElementId>,
    icon: IconName,
    label: impl Into<SharedString>,
    on: bool,
    cx: &App,
) -> BaseButton {
    let tokens = tokens(cx);
    let (fg, hover, pressed) = (
        color(tokens.fg),
        color(tokens.hover),
        color(tokens.sel_strong),
    );
    BaseButton::new(id)
        .accessibility_label(label)
        .size(px(HIT_LG))
        .flex_none()
        .justify_center()
        .text_color(color(if on { tokens.fg } else { tokens.fg2 }))
        .when(on, |button| button.bg(hover))
        .hover(move |style| style.bg(hover).text_color(fg))
        .active(move |style| style.bg(pressed).text_color(fg))
        .child(Icon::new(icon).size(px(ICON)).flex_none())
}

/// An option of the find bar that stays on until clicked again: `bg` in an `edge` border while on.
pub fn option(
    id: impl Into<ElementId>,
    icon: IconName,
    label: impl Into<SharedString>,
    on: bool,
    cx: &App,
) -> BaseButton {
    let tokens = tokens(cx);
    let (fg, hover) = (color(tokens.fg), color(tokens.hover));
    BaseButton::new(id)
        .accessibility_label(label)
        .aria_toggled(if on {
            accesskit::Toggled::True
        } else {
            accesskit::Toggled::False
        })
        .size(px(HIT_LG))
        .flex_none()
        .justify_center()
        .border_1()
        .map(|button| {
            if on {
                button
                    .bg(color(tokens.bg))
                    .border_color(color(tokens.edge))
                    .text_color(fg)
            } else {
                button
                    .border_color(transparent_black())
                    .text_color(color(tokens.fg2))
                    .hover(move |style| style.bg(hover).text_color(fg))
            }
        })
        .child(Icon::new(icon).size(px(ICON)).flex_none())
}

/// A labeled button 24 high with 12 px text, for rows and bars.
pub fn small(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    let label = label.into();
    Button::new(id)
        .with_size(px(HIT))
        .h(px(HIT))
        .px(px(9.))
        .text_size(px(TEXT_SM))
        .accessibility_label(label.clone())
        .child(label)
}

/// A control of the title bar keeps its presses: gpui-component's `TitleBar` zooms the window
/// on a double click anywhere inside it, buttons included. Only the bar's empty space is left to
/// zoom and drag the window.
pub fn in_title_bar<E: InteractiveElement>(control: E) -> E {
    control.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}
