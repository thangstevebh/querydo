//! Toasts: a thing done with no place of its own to say so. Bottom right, 12 from the status bar
//! and the window's edge, or from the line under a grid when one shows, so it covers none of its
//! buttons; 320 wide; `bg` in a 1 px `edge` with a 3 px strip of the tone, a 16 px icon, a small
//! button for one thing to do, × at 24.
//!
//! One at a time: a new one takes the place of the last. Ok and Info go after 4 seconds, 8 with a
//! button, and stay while a pointer that moved onto them is there; Warn and Err stay until closed.
//! While a dialog is open, a toast from elsewhere waits for it to close; one caused inside that
//! dialog shows at once, over it.
//!
//! A thing under way in the background has a toast of its own, with its progress and no ×: it stays
//! until that ends, and the others stand above it.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;
use rust_i18n::t;

use super::Tone;
use super::button::{Look, small_button};
use super::tooltip::Tooltip;
use crate::theme::{ICON, ICON_SM, TEXT, color, tokens};

pub const HIDE_AFTER: Duration = Duration::from_secs(4);
/// Time to read the words and then press the button.
pub const HIDE_WITH_BUTTON_AFTER: Duration = Duration::from_secs(8);
const WIDTH: f32 = 320.;
const MARGIN: f32 = 12.;

pub type Run = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct Toast {
    tone: Tone,
    text: SharedString,
    actions: Vec<(SharedString, Run)>,
    in_dialog: bool,
}

/// What goes on in the background, while it does.
pub struct UnderWay {
    pub icon: IconName,
    pub text: SharedString,
    /// From 0 to 1.
    pub done: f32,
    /// Cancel was pressed.
    pub cancelling: bool,
    pub on_show: Run,
    pub on_cancel: Run,
}

impl Toast {
    pub fn new(tone: Tone, text: impl Into<SharedString>) -> Self {
        Self {
            tone,
            text: text.into(),
            actions: Vec::new(),
            in_dialog: false,
        }
    }

    /// A button for a thing to do now, as Show Tab; it closes the toast.
    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        run: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.actions.push((label.into(), Rc::new(run)));
        self
    }

    /// Caused inside the dialog that is open: it shows at once, over the dialog.
    pub fn in_dialog(mut self) -> Self {
        self.in_dialog = true;
        self
    }

    fn goes_by_itself(&self) -> bool {
        matches!(self.tone, Tone::Ok | Tone::Info)
    }

    fn hides_after(&self) -> Duration {
        if self.actions.is_empty() {
            HIDE_AFTER
        } else {
            HIDE_WITH_BUTTON_AFTER
        }
    }
}

pub struct Toasts {
    shown: Option<Toast>,
    under_way: Option<UnderWay>,
    /// A dialog is open.
    held: bool,
    hovered: bool,
    timer: Option<Task<()>>,
    /// The status bar's height: the toast stands above it.
    above: f32,
    /// The line under the grid shown over the status bar, if any.
    lift: f32,
}

impl Toasts {
    pub fn new(above: f32) -> Self {
        Self {
            shown: None,
            under_way: None,
            held: false,
            hovered: false,
            timer: None,
            above,
            lift: 0.,
        }
    }

    pub fn show(&mut self, toast: Toast, cx: &mut Context<Self>) {
        self.shown = Some(toast);
        self.hovered = false;
        self.timer = None;
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.shown = None;
        self.timer = None;
        cx.notify();
    }

    /// Sets or takes away the toast of what goes on in the background.
    pub fn under_way(&mut self, under_way: Option<UnderWay>, cx: &mut Context<Self>) {
        let says = |toast: &Option<UnderWay>| {
            toast
                .as_ref()
                .map(|toast| (toast.text.clone(), toast.done, toast.cancelling))
        };
        if says(&self.under_way) != says(&under_way) {
            self.under_way = under_way;
            cx.notify();
        }
    }

    /// The window says whether a dialog is open, as it draws.
    pub fn hold(&mut self, held: bool) {
        self.held = held;
    }

    /// The window says how high the line under the grid is, as it draws: 0 without one.
    pub fn lift(&mut self, lift: f32) {
        self.lift = lift;
    }

    /// The seconds start when the toast is first drawn, so one that waited for a dialog still
    /// has them.
    fn start_timer(&mut self, after: Duration, cx: &mut Context<Self>) {
        self.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            let _ = this.update(cx, |this, cx| {
                this.timer = None;
                this.shown = None;
                cx.notify();
            });
        }));
    }

    fn hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.hovered = hovered;
        self.timer = None;
        cx.notify();
    }
}

/// The box of every toast: the strip of its color, the icon, then `content`.
fn boxed(id: &'static str, icon: IconName, ink: Hsla, content: Div, cx: &App) -> Stateful<Div> {
    let tokens = tokens(cx);
    h_flex()
        .id(id)
        .w(px(WIDTH))
        .items_stretch()
        .bg(color(tokens.bg))
        .border_t_1()
        .border_r_1()
        .border_b_1()
        .border_color(color(tokens.edge))
        .occlude()
        .child(div().w(px(3.)).flex_none().bg(ink))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_start()
                .gap(px(8.))
                .py(px(8.))
                .pl(px(9.))
                .pr(px(6.))
                .text_size(px(TEXT))
                .line_height(relative(1.45))
                .text_color(color(tokens.fg))
                .child(
                    Icon::new(icon)
                        .size(px(ICON))
                        .mt(px(1.))
                        .flex_none()
                        .text_color(ink),
                )
                .child(content),
        )
}

const ACTIONS: [&str; 2] = ["toast-action", "toast-action-2"];

impl Toasts {
    fn shown_toast(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let toast = self
            .shown
            .as_ref()
            .filter(|toast| !self.held || toast.in_dialog)?;
        if toast.goes_by_itself() && !self.hovered && self.timer.is_none() {
            self.start_timer(toast.hides_after(), cx);
        }
        let toast = self.shown.as_ref()?;
        let tokens = tokens(cx);
        let actions = ACTIONS
            .into_iter()
            .zip(toast.actions.clone())
            .map(|(id, (label, run))| {
                small_button(id, None, label, Look::Plain, tokens.bg, cx).on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.close(cx);
                        run(window, cx);
                    },
                ))
            });
        let actions =
            (!toast.actions.is_empty()).then(|| h_flex().mt(px(6.)).gap(px(6.)).children(actions));
        let close = super::tooltip::around(
            "toast-close-tip",
            super::button::icon_button("toast-close", IconName::X, ICON_SM, t!("toast.close"))
                .ghost()
                .text_color(color(tokens.fg2))
                .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            Tooltip::new("toast-close-tooltip", t!("toast.close")),
        )
        .my(px(-3.));
        let content = h_flex()
            .flex_1()
            .min_w_0()
            .items_start()
            .gap(px(8.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(super::wrap::keep_units(&toast.text))
                    .children(actions),
            )
            .child(close);
        let ink = color(toast.tone.color(tokens));
        let toast = boxed("toast", toast.tone.icon(), ink, content, cx)
            .test_support()
            .aria_label(toast.text.clone())
            // A toast that shows under a still pointer, as over the button just clicked, is
            // hovered without being pointed at: only a move onto it holds it.
            .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, _, cx| {
                if !this.hovered {
                    this.hover(true, cx);
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && this.hovered {
                    this.hover(false, cx);
                }
            }));
        Some(toast.into_any_element())
    }

    fn under_way_toast(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let toast = self.under_way.as_ref().filter(|_| !self.held)?;
        let tokens = tokens(cx);
        let (show, cancel) = (toast.on_show.clone(), toast.on_cancel.clone());
        let button = |id: &'static str, label, cx: &App| {
            small_button(id, None, label, Look::Plain, tokens.bg, cx)
        };
        let cancel_label = match toast.cancelling {
            true => t!("toast.cancelling"),
            false => t!("toast.cancel"),
        };
        let content = v_flex()
            .flex_1()
            .min_w_0()
            .child(super::wrap::keep_units(&toast.text))
            .child(
                h_flex()
                    .mt(px(6.))
                    .child(super::progress::wide(toast.done, cx)),
            )
            .child(
                h_flex()
                    .mt(px(6.))
                    .gap(px(6.))
                    .child(
                        button("under-way-show", t!("toast.show"), cx)
                            .on_click(move |_, window, cx| show(window, cx)),
                    )
                    .child(super::button::off(
                        button("under-way-cancel", cancel_label, cx)
                            .on_click(move |_, window, cx| cancel(window, cx)),
                        toast.cancelling,
                    )),
            );
        let ink = color(tokens.accent);
        let toast = boxed("under-way", toast.icon, ink, content, cx)
            .test_support()
            .aria_label(toast.text.clone());
        Some(toast.into_any_element())
    }
}

impl Render for Toasts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.shown_toast(cx);
        let under_way = self.under_way_toast(cx);
        if shown.is_none() && under_way.is_none() {
            return div().into_any_element();
        }
        v_flex()
            .absolute()
            .right(px(MARGIN))
            .bottom(px(self.above + self.lift + MARGIN))
            .gap(px(MARGIN))
            .children(shown)
            .children(under_way)
            .into_any_element()
    }
}
