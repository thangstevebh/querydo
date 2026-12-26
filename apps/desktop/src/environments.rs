//! Environments: the page of Settings that adds, edits and deletes them, and the marks that show
//! the environment of a connection.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::{Button as BaseButton, FocusTrapElement as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_store::{
    ConnectionStore, Environment, EnvironmentColor, EnvironmentId, Safety, StoreError,
    check_environment_name, check_label,
};
use rust_i18n::t;

use crate::dialog;
use crate::sidebar::Connections;
use crate::theme::{
    TEXT_SM, TEXT_XS, color, environment_color, on_environment_color, secondary, tokens,
};
use crate::ui::Tone;
use crate::ui::button::Look;
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::toggle::Checkbox;
use crate::ui::{self, Size};
use crate::watchdog;

/// Room for the longest word of a timeout; with less beside them, the times go under the words.
const TIMEOUT_WORDS_MIN: f32 = 96.;

const fn minutes(count: u64) -> Option<Duration> {
    Some(Duration::from_secs(count * 60))
}

/// The choices of both timeouts. The file may hold others, written by hand.
pub const TIMEOUTS: [Option<Duration>; 7] = [
    minutes(1),
    minutes(2),
    minutes(5),
    minutes(15),
    minutes(30),
    minutes(60),
    None,
];

/// "2 min", "1 hour", "Never"; a time written by hand in the file reads in the largest unit
/// that divides it, as "7 min" or "90 sec".
pub fn timeout_text(timeout: Option<Duration>) -> SharedString {
    let Some(timeout) = timeout else {
        return t!("environments.never").into();
    };
    let seconds = timeout.as_secs();
    match seconds {
        3600 => t!("environments.hour").into(),
        seconds if seconds % 3600 == 0 => t!("environments.hours", count = seconds / 3600).into(),
        seconds if seconds % 60 == 0 => t!("environments.minutes", count = seconds / 60).into(),
        seconds => t!("environments.seconds", count = seconds).into(),
    }
}

pub fn color_name(environment: EnvironmentColor) -> SharedString {
    match environment {
        EnvironmentColor::Red => t!("environments.color.red"),
        EnvironmentColor::Orange => t!("environments.color.orange"),
        EnvironmentColor::Amber => t!("environments.color.amber"),
        EnvironmentColor::Green => t!("environments.color.green"),
        EnvironmentColor::Teal => t!("environments.color.teal"),
        EnvironmentColor::Blue => t!("environments.color.blue"),
        EnvironmentColor::Purple => t!("environments.color.purple"),
        EnvironmentColor::Gray => t!("environments.color.gray"),
    }
    .into()
}

/// A round dot of the environment's color.
pub fn dot(environment: EnvironmentColor, size: f32, cx: &App) -> Div {
    crate::ui::label::dot(environment_color(environment, cx), size)
}

/// The label of an environment, in capitals on its color.
pub fn badge(label: &str, environment: EnvironmentColor, cx: &App) -> Div {
    crate::ui::label::badge(
        label,
        environment_color(environment, cx),
        on_environment_color(cx),
    )
}

/// The store's reason as a sentence of the dialog.
fn sentence(error: &StoreError) -> SharedString {
    let text = error.to_string();
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()).into(),
        None => SharedString::default(),
    }
}

pub enum EnvironmentsEvent {
    /// A change reached the file: the window reads it again for the marks.
    Changed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Timeout {
    Close,
    Rollback,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    Name,
    Label,
}

/// Asking before an environment in use goes.
struct Deleting {
    id: EnvironmentId,
    name: String,
    users: Vec<String>,
}

pub struct EnvironmentsPage {
    store: Option<Arc<ConnectionStore>>,
    /// `None` until the file is read.
    environments: Option<Vec<Environment>>,
    /// The names of the connections on each environment, in file order.
    users: HashMap<EnvironmentId, Vec<String>>,
    selected: usize,
    name: Entity<InputState>,
    label: Entity<InputState>,
    /// What the Label field holds now, for the label beside it.
    typed_label: String,
    /// A field whose text is not written, and why.
    problem: Option<(Field, SharedString)>,
    /// A read or a write that failed.
    failure: Option<SharedString>,
    menu: Option<(Timeout, Entity<MenuState>)>,
    deleting: Option<Deleting>,
    /// Writes go one after another, so an earlier one never lands over a later one.
    writing: Option<Task<()>>,
    reading: Option<Task<()>>,
    /// Of the Settings dialog, which has the keys while nothing inside the page has them.
    focus: FocusHandle,
    list_focus: FocusHandle,
    list_scroll: ScrollHandle,
    /// The question before a delete, and its Cancel, which has the focus when it opens.
    delete_focus: FocusHandle,
    cancel_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<EnvironmentsEvent> for EnvironmentsPage {}

impl EnvironmentsPage {
    /// `select` picks an environment once the file is read.
    pub fn new(
        select: Option<EnvironmentId>,
        focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx));
        let label = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(
                &name,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => this.recheck(Field::Name, cx),
                    InputEvent::Blur => {
                        this.commit(Field::Name, cx);
                    }
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &label,
                window,
                |this, label, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        this.typed_label = label.read(cx).value().trim().to_owned();
                        this.recheck(Field::Label, cx);
                        cx.notify();
                    }
                    InputEvent::Blur => {
                        this.commit(Field::Label, cx);
                    }
                    _ => {}
                },
            ),
        ];
        let mut dialog = Self {
            store: cx.try_global::<Connections>().map(|c| c.0.clone()),
            environments: None,
            users: HashMap::new(),
            selected: 0,
            name,
            label,
            typed_label: String::new(),
            problem: None,
            failure: None,
            menu: None,
            deleting: None,
            writing: None,
            reading: None,
            focus,
            list_focus: cx.focus_handle(),
            list_scroll: ScrollHandle::new(),
            delete_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        dialog.read(select, window, cx);
        dialog
    }

    /// As they are now, for the connection dialog under Settings.
    pub fn environments(&self) -> Vec<Environment> {
        self.environments.clone().unwrap_or_default()
    }

    fn read(&mut self, select: Option<EnvironmentId>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else {
            self.environments = Some(Vec::new());
            self.failure = Some(t!("connection.no_store").into());
            return;
        };
        self.reading = Some(cx.spawn_in(window, async move |this, cx| {
            let listed = cx
                .background_executor()
                .spawn(async move { store.list() })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match listed {
                    Ok(listing) => {
                        let mut users: HashMap<EnvironmentId, Vec<String>> = HashMap::new();
                        for saved in &listing.connections {
                            if let Some(id) = saved.environment {
                                users.entry(id).or_default().push(saved.name.clone());
                            }
                        }
                        this.selected = select
                            .and_then(|id| {
                                listing
                                    .environments
                                    .iter()
                                    .position(|environment| environment.id == id)
                            })
                            .unwrap_or(0);
                        this.users = users;
                        this.environments = Some(listing.environments);
                    }
                    Err(error) => {
                        this.environments = Some(Vec::new());
                        this.failure = Some(t!("environments.unreadable", reason = error).into());
                    }
                }
                this.show_selected(window, cx);
            });
        }));
    }

    fn current(&self) -> Option<&Environment> {
        self.environments.as_ref()?.get(self.selected)
    }

    /// The fields take the selected environment's name and label.
    fn show_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (name, label) = self
            .current()
            .map(|environment| (environment.name.clone(), environment.label.clone()))
            .unwrap_or_default();
        self.name
            .update(cx, |state, cx| state.set_value(name, window, cx));
        self.label
            .update(cx, |state, cx| state.set_value(label.clone(), window, cx));
        self.typed_label = label;
        self.problem = None;
        self.list_scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    /// A field that breaks the rules keeps the selection where it is, with the reason.
    fn select(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.commit(Field::Name, cx) || !self.commit(Field::Label, cx) {
            return;
        }
        self.selected = ix;
        self.close_menu(window, cx);
        self.show_selected(window, cx);
        window.focus(&self.list_focus, cx);
    }

    fn text(&self, field: Field, cx: &App) -> String {
        let state = match field {
            Field::Name => &self.name,
            Field::Label => &self.label,
        };
        state.read(cx).value().trim().to_owned()
    }

    fn verify(
        &self,
        field: Field,
        environment: &Environment,
        text: &str,
    ) -> Result<(), StoreError> {
        match field {
            Field::Name => check_environment_name(text).and_then(|()| {
                let taken = self.environments.iter().flatten().any(|other| {
                    other.id != environment.id && other.name.to_lowercase() == text.to_lowercase()
                });
                if taken {
                    Err(StoreError::EnvironmentNameTaken(text.to_owned()))
                } else {
                    Ok(())
                }
            }),
            Field::Label => check_label(text),
        }
    }

    /// The reason under a field goes as soon as its text is good again, before the field is left:
    /// otherwise the line goes on the press that leaves it, and Done moves out from under the
    /// pointer before the release.
    fn recheck(&mut self, field: Field, cx: &mut Context<Self>) {
        if self.problem.as_ref().is_none_or(|(at, _)| *at != field) {
            return;
        }
        let Some(environment) = self.current() else {
            return;
        };
        if self
            .verify(field, environment, &self.text(field, cx))
            .is_ok()
        {
            self.problem = None;
            cx.notify();
        }
    }

    /// Writes the Name or Label field when its text is new and passes the rules of the store;
    /// otherwise says why under the field and writes nothing.
    fn commit(&mut self, field: Field, cx: &mut Context<Self>) -> bool {
        let Some(mut environment) = self.current().cloned() else {
            return true;
        };
        let text = self.text(field, cx);
        if let Err(error) = self.verify(field, &environment, &text) {
            self.problem = Some((field, sentence(&error)));
            cx.notify();
            return false;
        }
        if self.problem.as_ref().is_some_and(|(at, _)| *at == field) {
            self.problem = None;
            cx.notify();
        }
        let old = match field {
            Field::Name => &mut environment.name,
            Field::Label => &mut environment.label,
        };
        if *old == text {
            return true;
        }
        *old = text;
        self.update(environment, cx);
        true
    }

    /// Takes `environment` in place of the one with its id, and writes it.
    fn update(&mut self, environment: Environment, cx: &mut Context<Self>) {
        let Some(slot) = self
            .environments
            .iter_mut()
            .flatten()
            .find(|other| other.id == environment.id)
        else {
            return;
        };
        *slot = environment.clone();
        cx.notify();
        self.write(cx, move |store| store.update_environment(&environment));
    }

    fn change(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Environment)) {
        if let Some(mut environment) = self.current().cloned() {
            edit(&mut environment);
            self.update(environment, cx);
        }
    }

    fn write(
        &mut self,
        cx: &mut Context<Self>,
        write: impl FnOnce(&ConnectionStore) -> Result<(), StoreError> + Send + 'static,
    ) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let before = self.writing.take();
        self.writing = Some(cx.spawn(async move |this, cx| {
            if let Some(before) = before {
                before.await;
            }
            let written = cx
                .background_executor()
                .spawn(async move { write(&store) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match written {
                    Ok(()) => cx.emit(EnvironmentsEvent::Changed),
                    Err(error) => {
                        this.failure = Some(t!("environments.not_saved", reason = error).into())
                    }
                }
                cx.notify();
            });
        }));
    }

    /// `+`: a new environment that asks before dangerous statements, as one without an environment
    /// does.
    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.environments.is_none()
            || !self.commit(Field::Name, cx)
            || !self.commit(Field::Label, cx)
        {
            return;
        }
        let environments = self.environments.as_deref().unwrap_or_default();
        let taken = |name: &str| {
            environments
                .iter()
                .any(|environment| environment.name.to_lowercase() == name.to_lowercase())
        };
        let base = t!("environments.new_name").to_string();
        let name = std::iter::once(base.clone())
            .chain((2..).map(|number| format!("{base} {number}")))
            .find(|name| !taken(name))
            .unwrap_or(base);
        let environment = Environment {
            id: EnvironmentId::new(),
            name,
            label: t!("environments.new_label").into(),
            color: EnvironmentColor::Gray,
            read_only: false,
            safety: Safety::NO_ENVIRONMENT,
        };
        let added = environment.clone();
        if let Some(environments) = &mut self.environments {
            environments.push(environment);
            self.selected = environments.len() - 1;
        }
        self.write(cx, move |store| store.add_environment(&added));
        self.show_selected(window, cx);
        self.name.update(cx, |state, cx| {
            state.focus(window, cx);
            state.select_all(window, cx);
        });
    }

    /// `−`: an environment no connection uses goes without asking.
    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(environment) = self.current() else {
            return;
        };
        let users = self.users.get(&environment.id).cloned().unwrap_or_default();
        if users.is_empty() {
            let id = environment.id;
            self.delete(id, window, cx);
        } else {
            self.deleting = Some(Deleting {
                id: environment.id,
                name: environment.name.clone(),
                users,
            });
            window.focus(&self.cancel_focus, cx);
            cx.notify();
        }
    }

    fn delete(&mut self, id: EnvironmentId, window: &mut Window, cx: &mut Context<Self>) {
        if self.deleting.take().is_some() {
            window.focus(&self.focus, cx);
        }
        let Some(environments) = &mut self.environments else {
            return;
        };
        environments.retain(|environment| environment.id != id);
        self.selected = self.selected.min(environments.len().saturating_sub(1));
        self.users.remove(&id);
        self.write(cx, move |store| store.remove_environment(id).map(|_| ()));
        self.show_selected(window, cx);
        window.focus(&self.focus, cx);
    }

    fn open_menu(&mut self, menu: Timeout, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.menu.as_ref().map(|(open, _)| *open);
        self.close_menu(window, cx);
        if open == Some(menu) {
            return;
        }
        let value = self.current().map(|environment| match menu {
            Timeout::Close => environment.safety.idle_close,
            Timeout::Rollback => environment.safety.idle_rollback,
        });
        let checked = value.and_then(|value| TIMEOUTS.iter().position(|choice| *choice == value));
        self.menu = Some((menu, ui::menu::open(TIMEOUTS.len(), checked, window, cx)));
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, state)) = self.menu.take() {
            ui::menu::restore_focus(&state, window, cx);
            cx.notify();
        }
    }

    fn set_timeout(
        &mut self,
        menu: Timeout,
        timeout: Option<Duration>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_menu(window, cx);
        self.change(cx, |environment| match menu {
            Timeout::Close => environment.safety.idle_close = timeout,
            Timeout::Rollback => environment.safety.idle_rollback = timeout,
        });
    }

    /// Another page or Done: a field that breaks the rules keeps the page open, with the reason.
    pub fn leave(&mut self, cx: &mut Context<Self>) -> bool {
        self.commit(Field::Name, cx) && self.commit(Field::Label, cx)
    }

    /// `Esc`: what breaks the rules is left out.
    pub fn keep_valid(&mut self, cx: &mut Context<Self>) {
        self.commit(Field::Name, cx);
        self.commit(Field::Label, cx);
    }

    /// `Enter` and `Esc` close the question before a delete, or a menu, before the dialog.
    pub fn close_inner(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.deleting.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
            true
        } else if self.menu.is_some() {
            self.close_menu(window, cx);
            true
        } else {
            false
        }
    }

    /// Over the whole of Settings, as it was over the Environments dialog.
    pub fn delete_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let deleting = self.deleting.as_ref()?;
        Some(self.delete_dialog(deleting, cx))
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let environments = self.environments.as_deref().unwrap_or_default();
        let rows = environments.iter().enumerate().map(|(ix, environment)| {
            let selected = ix == self.selected;
            let count = self.users.get(&environment.id).map_or(0, Vec::len);
            let name: SharedString = environment.name.clone().into();
            ui::list::row(("environment", ix), selected, cx)
                .on_click(cx.listener(move |this, _, window, cx| this.select(ix, window, cx)))
                .test_support()
                .aria_label(name.clone())
                .aria_description(count.to_string())
                .aria_selected(selected)
                .child(dot(environment.color, 8., cx))
                .child(div().min_w_0().truncate().child(name))
                .child(div().flex_1())
                .child(
                    div()
                        .flex_none()
                        .text_size(px(TEXT_XS))
                        .text_color(color(secondary(selected, tokens)))
                        .child(count.to_string()),
                )
        });
        let tool = |id: &'static str, icon: IconName, label: SharedString, disabled: bool| {
            ui::button::off(
                ui::button::small_button(id, Some(icon), label, Look::Plain, tokens.side, cx),
                disabled,
            )
        };
        let loaded = self.environments.is_some();
        let labels = environments
            .iter()
            .map(|environment| SharedString::from(environment.name.clone()))
            .collect();
        let current = (!environments.is_empty()).then_some(self.selected);
        let list = ui::list::keys(
            v_flex()
                .id("environment-list")
                .test_support()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.list_scroll)
                .gap(px(1.)),
            &self.list_focus,
            tokens.side,
            labels,
            current,
            ui::listen_with(cx, |this: &mut Self, ix: usize, window, cx| {
                this.select(ix, window, cx);
            }),
            cx,
        )
        .children(rows);
        v_flex()
            .w(px(180.))
            .flex_none()
            .p(px(6.))
            .bg(color(tokens.side))
            .border_r_1()
            .border_color(color(tokens.line))
            .child(list)
            .child(div().flex_1())
            .child(
                h_flex()
                    .flex_none()
                    .pt(px(10.))
                    .gap(px(8.))
                    .child(
                        tool(
                            "add-environment",
                            IconName::Plus,
                            t!("environments.add").into(),
                            !loaded,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                    )
                    .child(
                        tool(
                            "remove-environment",
                            IconName::Minus,
                            t!("environments.remove").into(),
                            self.current().is_none(),
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.remove(window, cx))),
                    ),
            )
    }

    fn problem_of(&self, field: Field, cx: &App) -> Option<AnyElement> {
        let (at, text) = self.problem.as_ref()?;
        (*at == field).then(|| {
            let id = match field {
                Field::Name => "environment-name-problem",
                Field::Label => "environment-label-problem",
            };
            div()
                .id(id)
                .mt(px(3.))
                .text_size(px(TEXT_SM))
                .text_color(color(tokens(cx).err))
                .test_support()
                .aria_label(text.clone())
                .child(text.clone())
                .into_any_element()
        })
    }

    fn check(
        &self,
        id: &'static str,
        label: SharedString,
        on: bool,
        flip: fn(&mut Environment),
        cx: &mut Context<Self>,
    ) -> Checkbox {
        Checkbox::new(
            id,
            label,
            on,
            dialog::background(cx),
            ui::listen(cx, move |this: &mut Self, _, cx| this.change(cx, flip)),
        )
    }

    fn colors(&self, current: EnvironmentColor, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        h_flex()
            .flex_wrap()
            .children(
                EnvironmentColor::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(ix, choice)| {
                        let on = choice == current;
                        let ring = ui::button::focus_ring(dialog::background(cx), tokens);
                        BaseButton::new(("environment-color", ix))
                            .focus_visible(move |style| style.shadow(ring.clone()))
                            .accessibility_label(color_name(choice))
                            .selected(on)
                            .aria_selected(on)
                            .size(px(24.))
                            .p(px(2.))
                            .rounded_full()
                            .border_2()
                            .border_color(if on {
                                color(tokens.accent)
                            } else {
                                transparent_black()
                            })
                            .child(dot(choice, 16., cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.change(cx, |environment| environment.color = choice)
                            }))
                    }),
            )
    }

    fn timeout(
        &self,
        menu: Timeout,
        text: SharedString,
        hint: SharedString,
        value: Option<Duration>,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = match menu {
            Timeout::Close => "timeout-close",
            Timeout::Rollback => "timeout-rollback",
        };
        let shown = timeout_text(value);
        let open = self.menu.as_ref().filter(|(open, _)| *open == menu);
        v_flex()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        div()
                            .id((id, 0usize))
                            .test_support()
                            .aria_label(text.clone())
                            .flex_1()
                            .min_w(px(TIMEOUT_WORDS_MIN))
                            .child(text),
                    )
                    .child(
                        div()
                            .relative()
                            .w(px(112.))
                            .flex_none()
                            .child(
                                ui::picker::picker(
                                    id,
                                    Size::Regular,
                                    open.is_some(),
                                    dialog::background(cx),
                                    ui::listen(cx, move |this: &mut Self, window, cx| {
                                        this.open_menu(menu, window, cx)
                                    }),
                                    cx,
                                )
                                .accessibility_label(shown.clone())
                                .w_full()
                                .child(ui::picker::value(shown))
                                .child(ui::picker::chevron(cx)),
                            )
                            .when_some(open, |this, (_, state)| {
                                this.child(ui::menu::below(
                                    self.timeout_menu(state, menu, value, cx),
                                    true,
                                ))
                            }),
                    ),
            )
            .child(ui::field::hint(hint, cx).mt(px(2.)).mb(px(6.)))
    }

    fn timeout_menu(
        &self,
        state: &Entity<MenuState>,
        menu: Timeout,
        value: Option<Duration>,
        cx: &mut Context<Self>,
    ) -> Menu {
        let items = TIMEOUTS
            .into_iter()
            .enumerate()
            .map(|(ix, choice)| {
                MenuItem::new(("timeout-option", ix), timeout_text(choice))
                    .checked(choice == value)
                    .rule_before(choice.is_none())
                    .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                        this.set_timeout(menu, choice, window, cx)
                    }))
            })
            .collect::<Vec<_>>();
        Menu::new(
            "timeout-menu",
            state,
            200.,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_menu(window, cx)
            }),
        )
        .items(items)
    }

    fn editor(&self, environment: &Environment, cx: &mut Context<Self>) -> Div {
        let safety = environment.safety;
        let label_preview =
            (!self.typed_label.is_empty()).then(|| badge(&self.typed_label, environment.color, cx));
        dialog::body()
            .flex_1()
            .min_w_0()
            .child(ui::field::field(
                t!("environments.field.name"),
                v_flex()
                    .child(ui::input::input(
                        &self.name,
                        "environment-name",
                        Size::Regular,
                    ))
                    .children(self.problem_of(Field::Name, cx)),
                cx,
            ))
            .child(ui::field::field(
                t!("environments.field.label"),
                v_flex()
                    .child(
                        h_flex()
                            .gap(px(10.))
                            .child(div().w(px(96.)).flex_none().child(ui::input::input(
                                &self.label,
                                "environment-label",
                                Size::Regular,
                            )))
                            .children(label_preview),
                    )
                    .children(self.problem_of(Field::Label, cx))
                    .child(ui::field::hint(t!("environments.hint.label"), cx)),
                cx,
            ))
            .child(ui::field::field_24(
                t!("environments.field.color"),
                self.colors(environment.color, cx),
                cx,
            ))
            .child(ui::field::field_24(
                t!("environments.field.safety"),
                v_flex()
                    .items_start()
                    .child(self.check(
                        "safety-confirm",
                        t!("environments.confirm").into(),
                        safety.confirm,
                        |environment| environment.safety.confirm = !environment.safety.confirm,
                        cx,
                    ))
                    .child(self.check(
                        "safety-read-only",
                        t!("environments.read_only").into(),
                        environment.read_only,
                        |environment| environment.read_only = !environment.read_only,
                        cx,
                    ))
                    .child(self.check(
                        "safety-manual-commit",
                        t!("environments.manual_commit").into(),
                        safety.manual_commit,
                        |environment| {
                            environment.safety.manual_commit = !environment.safety.manual_commit
                        },
                        cx,
                    ))
                    .child(ui::field::hint(t!("environments.hint.safety"), cx)),
                cx,
            ))
            .child(ui::field::field(
                t!("environments.field.timeouts"),
                v_flex()
                    .gap(px(4.))
                    .child(self.timeout(
                        Timeout::Close,
                        t!("environments.idle_close").into(),
                        t!("environments.hint.idle_close").into(),
                        safety.idle_close,
                        cx,
                    ))
                    .child(self.timeout(
                        Timeout::Rollback,
                        t!("environments.idle_rollback").into(),
                        t!("environments.hint.idle_rollback").into(),
                        safety.idle_rollback,
                        cx,
                    )),
                cx,
            ))
    }

    fn delete_dialog(&self, deleting: &Deleting, cx: &mut Context<Self>) -> AnyElement {
        const SHOWN: usize = 5;
        let mut names = deleting.users[..deleting.users.len().min(SHOWN)].join(", ");
        if deleting.users.len() > SHOWN {
            names = t!(
                "environments.delete_more",
                names = names,
                count = deleting.users.len() - SHOWN
            )
            .into();
        }
        let explanation = if deleting.users.len() == 1 {
            t!("environments.delete_one", names = names)
        } else {
            t!(
                "environments.delete_many",
                count = deleting.users.len(),
                names = names
            )
        };
        let id = deleting.id;
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(48.))
            .bg(color(dialog::scrim(cx)))
            .child(
                dialog::panel("delete-environment-dialog", 460., cx)
                    .test_support()
                    .child(
                        dialog::heading()
                            .child(t!("environments.delete_title", name = deleting.name)),
                    )
                    .child(
                        div()
                            .id("delete-environment-explanation")
                            .test_support()
                            .aria_label(explanation.clone())
                            .child(dialog::explanation(explanation, cx)),
                    )
                    .child(dialog::body())
                    .child(
                        dialog::footer(cx)
                            .child(div().flex_1())
                            .child(
                                ui::button::button(
                                    "delete-environment-confirm",
                                    None,
                                    t!("environments.delete_confirm"),
                                    Look::Danger,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| this.delete(id, window, cx),
                                )),
                            )
                            .child(
                                ui::button::button(
                                    "delete-environment-cancel",
                                    None,
                                    t!("dialog.cancel"),
                                    Look::Primary,
                                    cx,
                                )
                                .track_focus(&self.cancel_focus)
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.deleting = None;
                                        window.focus(&this.focus, cx);
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .focus_trap("delete-environment-dialog", &self.delete_focus),
            )
            .into_any_element()
    }
}

impl Render for EnvironmentsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _doing = watchdog::doing("render the environments page");
        let editor = self
            .current()
            .cloned()
            .map(|environment| self.editor(&environment, cx).into_any_element())
            .unwrap_or_else(|| dialog::body().flex_1().into_any_element());
        let failure = self
            .failure
            .clone()
            .map(|text| ui::message::plain("environments-message", Tone::Err, text, cx));
        let tokens = tokens(cx);
        v_flex()
            .id("environments-page")
            .test_support()
            .size_full()
            .child(
                div()
                    .pt(px(14.))
                    .px(px(20.))
                    .text_color(color(tokens.fg2))
                    .child(t!("environments.explanation")),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .mt(px(12.))
                    .items_stretch()
                    .border_t_1()
                    .border_color(color(tokens.line))
                    .child(self.list(cx))
                    .child(
                        div()
                            .id("environment-editor")
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .overflow_y_scroll()
                            .child(editor),
                    ),
            )
            .children(failure.map(|message| div().px(px(20.)).py(px(12.)).child(message)))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{TIMEOUTS, timeout_text};

    #[test]
    fn timeouts_read_short() {
        let texts: Vec<_> = TIMEOUTS.into_iter().map(timeout_text).collect();
        assert_eq!(
            texts,
            [
                "1 min", "2 min", "5 min", "15 min", "30 min", "1 hour", "Never"
            ]
        );
        let text = |seconds| timeout_text(Some(Duration::from_secs(seconds)));
        assert_eq!(text(420), "7 min");
        assert_eq!(text(90), "90 sec");
        assert_eq!(text(7200), "2 hours");
        assert_eq!(text(5400), "90 min");
    }
}
