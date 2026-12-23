//! An SSH server's key not seen before: the connection that meets it asks the main window, which
//! shows [`HostKeyDialog`], and connects again once the key is saved.

use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rust_i18n::t;
use tokio::sync::{mpsc, oneshot};

use crate::dialog::{self, Confirm, Dismiss};
use crate::theme::{TEXT, TEXT_SM, color, tokens};
use crate::ui;
use crate::ui::button::Look;
use crate::watchdog;

/// What the question shows, and the key Trust and Connect saves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownKey {
    pub host: String,
    pub port: u16,
    /// The server in front of it.
    pub through: Option<String>,
    /// `ED25519`, as OpenSSH names it.
    pub key_type: String,
    pub fingerprint: String,
    /// As a known_hosts line holds it.
    pub key: String,
}

impl UnknownKey {
    /// `host:port`, with an IPv6 address in brackets.
    pub fn place(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

pub struct TrustRequest {
    pub key: UnknownKey,
    pub reply: oneshot::Sender<bool>,
}

/// Set by the main window. Without it, a connection fails with the error of the unknown key.
#[derive(Clone)]
pub struct HostKeyQuestions(pub mpsc::UnboundedSender<TrustRequest>);

impl Global for HostKeyQuestions {}

impl HostKeyQuestions {
    /// `None` when the window went before it answered.
    pub async fn ask(&self, key: UnknownKey) -> Option<bool> {
        let (reply, answer) = oneshot::channel();
        self.0.send(TrustRequest { key, reply }).ok()?;
        answer.await.ok()
    }
}

pub enum HostKeyEvent {
    Answered(bool),
}

pub struct HostKeyDialog {
    key: UnknownKey,
    focus: FocusHandle,
    /// `Enter` is Cancel, as `[y/N]` of `ssh`.
    cancel: FocusHandle,
}

impl EventEmitter<HostKeyEvent> for HostKeyDialog {}

impl HostKeyDialog {
    pub fn new(key: UnknownKey, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dialog = Self {
            key,
            focus: cx.focus_handle(),
            cancel: cx.focus_handle(),
        };
        window.focus(&dialog.cancel, cx);
        dialog
    }

    pub fn key(&self) -> &UnknownKey {
        &self.key
    }

    fn answer(&mut self, trust: bool, cx: &mut Context<Self>) {
        cx.emit(HostKeyEvent::Answered(trust));
    }

    fn details(&self, cx: &App) -> Div {
        let tokens = tokens(cx);
        let mono = cx.theme().mono_font_family.clone();
        let row = |label: SharedString, value: SharedString, mono: Option<SharedString>| {
            h_flex()
                .items_start()
                .gap(px(12.))
                .child(
                    div()
                        .w(px(96.))
                        .flex_none()
                        .text_color(color(tokens.fg2))
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when_some(mono, |value, family| {
                            value.font_family(family).text_size(px(TEXT_SM))
                        })
                        .child(value),
                )
        };
        v_flex()
            .gap(px(5.))
            .py(px(9.))
            .px(px(12.))
            .bg(color(tokens.bg))
            .border_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT))
            .line_height(relative(1.45))
            .child(row(
                t!("host_key.server").into(),
                self.key.place().into(),
                None,
            ))
            .when_some(self.key.through.clone(), |facts, through| {
                facts.child(
                    div()
                        .id("host-key-through")
                        .test_support()
                        .aria_label(SharedString::from(through.clone()))
                        .child(row(t!("host_key.through").into(), through.into(), None)),
                )
            })
            .child(row(
                t!("host_key.key").into(),
                self.key.key_type.clone().into(),
                None,
            ))
            .child(
                div()
                    .id("host-key-fingerprint")
                    .test_support()
                    .aria_label(SharedString::from(self.key.fingerprint.clone()))
                    .child(row(
                        t!("host_key.fingerprint").into(),
                        self.key.fingerprint.clone().into(),
                        Some(mono),
                    )),
            )
    }
}

impl Render for HostKeyDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _doing = watchdog::doing("render the host key question");
        let tokens = tokens(cx);
        dialog::panel("host-key-dialog", 580., cx)
            .key_context(dialog::CONTEXT)
            .on_action(cx.listener(|this, _: &Confirm, _, cx| this.answer(false, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.answer(false, cx)))
            .test_support()
            .child(dialog::heading().child(t!("host_key.title", host = self.key.host)))
            .child(dialog::explanation(t!("host_key.explanation"), cx))
            .child(
                dialog::body().child(self.details(cx)).child(
                    div()
                        .text_color(color(tokens.fg2))
                        .line_height(relative(1.5))
                        .child(t!("host_key.compare")),
                ),
            )
            .child(
                dialog::footer(cx)
                    .child(div().flex_1())
                    .child(
                        ui::button::button(
                            "trust-host",
                            None,
                            t!("host_key.trust"),
                            Look::Plain,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.answer(true, cx))),
                    )
                    .child(
                        ui::button::button("cancel", None, t!("dialog.cancel"), Look::Primary, cx)
                            .track_focus(&self.cancel)
                            .on_click(cx.listener(|this, _, _, cx| this.answer(false, cx))),
                    ),
            )
            .focus_trap("host-key-dialog", &self.focus)
    }
}
