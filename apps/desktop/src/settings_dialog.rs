//! Settings: a dialog in the window with four pages. A change is saved at once; Done or `Esc`
//! closes.

use gpui_kit::base::{FocusTrapElement as _, ObservedElement};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_store::{Environment, EnvironmentId};
use rust_i18n::t;

use crate::dialog::{self, Confirm, Dismiss};
use crate::environments::{EnvironmentsEvent, EnvironmentsPage};
use crate::settings::{self, DEFAULT_FONT, DEFAULT_SIZE, DEFAULT_UI_FONT, SIZES, Theme};
use crate::shortcuts::{self, Found, Group, Join, SHORTCUTS};
use crate::theme::{
    self, TEXT_SM, TEXT_XS, code_font, code_text, code_text_sm, color, editor_line, grid_row,
    tokens,
};
use crate::ui::Tone;
use crate::ui::button::Look;
use crate::ui::menu::{MenuItem, MenuState};
use crate::ui::segmented::Segmented;
use crate::ui::{self, Size};
use crate::{fonts, watchdog};

pub const WIDTH: f32 = 880.;
/// Of the Environments page, the tallest: every page keeps it, so the dialog does not jump.
pub const PAGE_HEIGHT: f32 = 520.;
const NAV_WIDTH: f32 = 180.;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Appearance,
    Editor,
    Shortcuts,
    Environments,
}

impl Page {
    pub const ALL: [Page; 4] = [
        Page::Appearance,
        Page::Editor,
        Page::Shortcuts,
        Page::Environments,
    ];

    fn name(self) -> SharedString {
        match self {
            Page::Appearance => t!("settings.page.appearance"),
            Page::Editor => t!("settings.page.editor"),
            Page::Shortcuts => t!("settings.page.shortcuts"),
            Page::Environments => t!("environments.title"),
        }
        .into()
    }
}

pub enum SettingsEvent {
    /// A change of the environments reached the file: the window reads it again for the marks.
    EnvironmentsChanged,
    /// Done or `Esc`, with the environments as they are now, for the connection dialog under it.
    Closed(Vec<Environment>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Menu {
    UiFont,
    Font,
    Size,
}

pub struct SettingsDialog {
    page: Page,
    environments: Entity<EnvironmentsPage>,
    keys_search: Entity<InputState>,
    menu: Option<(Menu, Entity<MenuState>)>,
    /// `settings.toml` could not be written; the change holds until the app quits.
    failure: Option<SharedString>,
    page_scroll: ScrollHandle,
    focus: FocusHandle,
    nav_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsDialog {}

impl SettingsDialog {
    /// `select` picks an environment on the Environments page.
    pub fn new(
        page: Page,
        select: Option<EnvironmentId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let environments = cx.new(|cx| EnvironmentsPage::new(select, focus.clone(), window, cx));
        let keys_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("settings.search_keys")));
        let subscriptions = vec![
            cx.subscribe(&environments, |_, _, event, cx| match event {
                EnvironmentsEvent::Changed => cx.emit(SettingsEvent::EnvironmentsChanged),
            }),
            cx.subscribe(&keys_search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        window.focus(&focus, cx);
        Self {
            page,
            environments,
            keys_search,
            menu: None,
            failure: None,
            page_scroll: ScrollHandle::new(),
            focus,
            nav_focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    pub fn page(&self) -> Page {
        self.page
    }

    /// Leaving Environments writes its fields, as Done did; a field that breaks the rules keeps the
    /// page, with the reason under it.
    fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if page == self.page {
            return;
        }
        if self.page == Page::Environments
            && !self.environments.update(cx, |page, cx| page.leave(cx))
        {
            return;
        }
        self.close_menu(window, cx);
        self.page = page;
        self.page_scroll.set_offset(Point::default());
        window.focus(&self.nav_focus, cx);
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut settings::Settings)) {
        let saved = settings::change(cx, edit);
        theme::apply(cx);
        self.failure = saved.err().map(|error| {
            tracing::warn!("cannot write the settings: {error}");
            t!("settings.not_saved", reason = error).into()
        });
        cx.notify();
    }

    fn open_menu(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        if self.open(menu) {
            return self.close_menu(window, cx);
        }
        self.close_menu(window, cx);
        let current = settings::get(cx);
        let (len, checked) = match menu {
            Menu::UiFont => (
                fonts::UI_CHOICES.len(),
                fonts::UI_CHOICES
                    .iter()
                    .position(|choice| choice.name == current.ui_font),
            ),
            Menu::Font => (
                fonts::CHOICES.len(),
                fonts::CHOICES
                    .iter()
                    .position(|choice| choice.name == current.font),
            ),
            Menu::Size => (
                SIZES.len(),
                SIZES.into_iter().position(|size| size == current.size),
            ),
        };
        self.menu = Some((menu, ui::menu::open(len, checked, window, cx)));
        cx.notify();
    }

    fn open(&self, menu: Menu) -> bool {
        self.menu.as_ref().is_some_and(|(open, _)| *open == menu)
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, state)) = self.menu.take() {
            ui::menu::restore_focus(&state, window, cx);
            cx.notify();
        }
    }

    fn pick_ui_font(&mut self, font: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        self.save(cx, |settings| settings.ui_font = font.to_owned());
    }

    fn pick_font(&mut self, font: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        self.save(cx, |settings| settings.font = font.to_owned());
    }

    fn pick_size(&mut self, size: u8, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        self.save(cx, |settings| settings.size = size);
    }

    /// `Enter`, the default button: Done.
    fn done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            return self.close_menu(window, cx);
        }
        if self.page == Page::Environments {
            let stays = self.environments.update(cx, |page, cx| {
                page.close_inner(window, cx) || !page.leave(cx)
            });
            if stays {
                return;
            }
        }
        self.close(cx);
    }

    /// `Esc`: on Environments, what breaks the rules is left out.
    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            return self.close_menu(window, cx);
        }
        if self.page == Page::Environments {
            let inner = self
                .environments
                .update(cx, |page, cx| page.close_inner(window, cx));
            if inner {
                return;
            }
            self.environments.update(cx, |page, cx| page.keep_valid(cx));
        }
        self.close(cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        let environments = self.environments.read(cx).environments();
        cx.emit(SettingsEvent::Closed(environments));
    }

    /// The pages, a list the keys move in.
    fn nav(&self, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        let current = Page::ALL.iter().position(|page| *page == self.page);
        let pages = ui::list::keys(
            v_flex().id("settings-nav").test_support().gap(px(1.)),
            &self.nav_focus,
            tokens.side,
            Page::ALL.map(Page::name).into(),
            current,
            ui::listen_with(cx, |this: &mut Self, ix: usize, window, cx| {
                this.show(Page::ALL[ix], window, cx);
            }),
            cx,
        )
        .children(Page::ALL.into_iter().enumerate().map(|(ix, page)| {
            let on = page == self.page;
            let name = page.name();
            ui::list::row(("settings-page", ix), on, cx)
                .on_click(cx.listener(move |this, _, window, cx| this.show(page, window, cx)))
                .test_support()
                .aria_label(name.clone())
                .aria_selected(on)
                .child(div().truncate().child(name))
        }));
        // The ring of the list is drawn around it, in this padding.
        v_flex()
            .w(px(NAV_WIDTH))
            .flex_none()
            .p(px(6.))
            .bg(color(tokens.side))
            .border_r_1()
            .border_color(color(tokens.line))
            .child(pages)
    }

    fn appearance(&self, cx: &mut Context<Self>) -> Div {
        let pinned = theme::pinned(cx);
        let settings = settings::get(cx);
        let selected = Theme::ALL
            .iter()
            .position(|choice| *choice == settings.theme)
            .unwrap_or_default();
        let segments = Theme::ALL
            .into_iter()
            .fold(
                Segmented::new(
                    "theme",
                    selected,
                    dialog::background(cx),
                    ui::listen_with(cx, |this: &mut Self, ix: usize, _, cx| {
                        this.save(cx, |settings| settings.theme = Theme::ALL[ix])
                    }),
                ),
                |segments, choice| match choice {
                    Theme::System => segments.choice("theme-system", t!("settings.theme_system")),
                    Theme::Light => segments.choice("theme-light", t!("settings.theme_light")),
                    Theme::Dark => segments.choice("theme-dark", t!("settings.theme_dark")),
                },
            )
            .disabled(pinned.is_some());
        let hint: SharedString = match pinned {
            Some(mode) => t!(
                "settings.pinned",
                value = if mode.is_dark() { "dark" } else { "light" }
            )
            .into(),
            None => {
                crate::system::on_linux(t!("settings.hint_theme"), t!("settings.hint_theme_linux"))
                    .into()
            }
        };
        dialog::body()
            .child(field(
                t!("settings.theme"),
                v_flex()
                    .items_start()
                    .child(segments)
                    .child(hint_line("theme-hint", hint, cx)),
                cx,
            ))
            .child(field(
                t!("settings.font"),
                v_flex()
                    .child(self.picker(
                        "ui-font-picker",
                        280.,
                        settings.ui_font.into(),
                        Menu::UiFont,
                        cx,
                    ))
                    .child(hint_line(
                        "ui-font-hint",
                        t!("settings.hint_ui_font").into(),
                        cx,
                    )),
                cx,
            ))
    }

    fn picker(
        &self,
        id: &'static str,
        width: f32,
        text: SharedString,
        menu: Menu,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.menu.as_ref().filter(|(open, _)| *open == menu);
        div()
            .relative()
            .w(px(width))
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
                .accessibility_label(text.clone())
                .w_full()
                .child(ui::picker::value(text))
                .child(ui::picker::chevron(cx)),
            )
            .when_some(open, |this, (_, state)| {
                let panel = match menu {
                    Menu::UiFont => self.ui_font_menu(state, cx),
                    Menu::Font => self.font_menu(state, cx),
                    Menu::Size => self.size_menu(state, cx),
                };
                this.child(ui::menu::below(panel, false))
            })
    }

    fn menu_panel(
        &self,
        id: &'static str,
        state: &Entity<MenuState>,
        width: f32,
        cx: &mut Context<Self>,
    ) -> ui::menu::Menu {
        ui::menu::Menu::new(
            id,
            state,
            width,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_menu(window, cx)
            }),
        )
    }

    /// A choice of a menu, with Default beside the one a new install takes.
    fn option(
        id: impl Into<ElementId>,
        text: SharedString,
        checked: bool,
        default: bool,
    ) -> MenuItem {
        let item = MenuItem::new(id, text).checked(checked);
        if default {
            item.trail(t!("settings.default"))
        } else {
            item
        }
    }

    fn ui_font_menu(&self, state: &Entity<MenuState>, cx: &mut Context<Self>) -> ui::menu::Menu {
        let current = settings::get(cx).ui_font;
        let options = fonts::UI_CHOICES
            .iter()
            .enumerate()
            .map(|(ix, choice)| {
                let name = choice.name;
                Self::option(
                    ("ui-font-option", ix),
                    name.into(),
                    name == current,
                    name == DEFAULT_UI_FONT,
                )
                .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                    this.pick_ui_font(name, window, cx)
                }))
            })
            .collect::<Vec<_>>();
        self.menu_panel("ui-font-menu", state, 280., cx)
            .items(options)
    }

    fn font_menu(&self, state: &Entity<MenuState>, cx: &mut Context<Self>) -> ui::menu::Menu {
        let current = settings::get(cx).font;
        let options = fonts::CHOICES
            .iter()
            .enumerate()
            .map(|(ix, choice)| {
                let name = choice.name;
                Self::option(
                    ("font-option", ix),
                    name.into(),
                    name == current,
                    name == DEFAULT_FONT,
                )
                .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                    this.pick_font(name, window, cx)
                }))
            })
            .collect::<Vec<_>>();
        self.menu_panel("font-menu", state, 280., cx).items(options)
    }

    fn size_menu(&self, state: &Entity<MenuState>, cx: &mut Context<Self>) -> ui::menu::Menu {
        let current = settings::get(cx).size;
        let options = SIZES
            .map(|size| {
                Self::option(
                    ("size-option", usize::from(size)),
                    size.to_string().into(),
                    size == current,
                    size == DEFAULT_SIZE,
                )
                .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                    this.pick_size(size, window, cx)
                }))
            })
            .collect::<Vec<_>>();
        self.menu_panel("size-menu", state, 140., cx).items(options)
    }

    fn editor(&self, cx: &mut Context<Self>) -> Div {
        let current = settings::get(cx);
        let font: SharedString = current.font.clone().into();
        dialog::body()
            .child(field(
                t!("settings.font"),
                v_flex()
                    .child(self.picker("font-picker", 280., font, Menu::Font, cx))
                    .child(hint_line("font-hint", t!("settings.hint_font").into(), cx)),
                cx,
            ))
            .child(field(
                t!("settings.size"),
                v_flex()
                    .child(self.picker(
                        "size-picker",
                        96.,
                        current.size.to_string().into(),
                        Menu::Size,
                        cx,
                    ))
                    .child(hint_line("size-hint", t!("settings.hint_size").into(), cx)),
                cx,
            ))
            .child(ui::field::field_24(
                // Wider than the label column; broken by hand, as Exact floats is.
                t!("settings.check_statements_lines"),
                ui::field::with_named_hint(
                    ui::toggle::Switch::new(
                        "check-statements",
                        t!("settings.check_statements"),
                        current.check_statements,
                        dialog::background(cx),
                        ui::listen(cx, |this: &mut Self, _, cx| {
                            this.save(cx, |settings| {
                                settings.check_statements = !settings.check_statements
                            })
                        }),
                    ),
                    "check-statements-hint",
                    t!("settings.hint_check_statements").into(),
                    cx,
                ),
                cx,
            ))
            .child(field(t!("settings.preview"), preview(cx), cx))
    }

    fn shortcuts(&self, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        let query = self.keys_search.read(cx).value().to_string();
        let mut list = v_flex()
            .id("shortcut-list")
            .test_support()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(10.))
            .border_t_1()
            .border_color(color(tokens.line));
        let mut any = false;
        for group in Group::ALL {
            let rows: Vec<_> = SHORTCUTS
                .iter()
                .enumerate()
                .filter(|(_, shortcut)| shortcut.group == group)
                .filter_map(|(ix, shortcut)| {
                    shortcuts::find(&query, shortcut).map(|found| (ix, shortcut, found))
                })
                .collect();
            if rows.is_empty() {
                continue;
            }
            any = true;
            list = list.child(
                ui::list::group(
                    ("shortcut-group", group as usize),
                    group.name().to_uppercase(),
                    cx,
                )
                .test_support()
                .aria_label(group.name()),
            );
            for (ix, shortcut, found) in rows {
                list = list.child(shortcut_row(ix, shortcut, &found, cx));
            }
        }
        if !any {
            list = list.child(
                div()
                    .id("no-shortcuts")
                    .test_support()
                    .aria_label(t!("settings.no_match"))
                    .px(px(20.))
                    .py(px(10.))
                    .text_color(color(tokens.fg2))
                    .child(t!("settings.no_match")),
            );
        }
        v_flex()
            .size_full()
            .child(
                div()
                    .pt(px(14.))
                    .px(px(20.))
                    .pb(px(6.))
                    .child(ui::input::search(
                        &self.keys_search,
                        "keys-search",
                        Size::Regular,
                        cx,
                    )),
            )
            .child(
                div()
                    .px(px(20.))
                    .pb(px(10.))
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.fg2))
                    .child(crate::system::on_linux(
                        t!("settings.hint_keys"),
                        t!("settings.hint_keys_linux"),
                    )),
            )
            .child(list)
    }
}

fn field(label: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> Div {
    ui::field::field(label, control, cx)
}

fn hint_line(id: &'static str, text: SharedString, cx: &App) -> ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .aria_label(text.clone())
        .mt(px(3.))
        .text_size(px(TEXT_SM))
        .text_color(color(tokens(cx).fg2))
        .child(text)
}

/// Three lines of the editor and two rows of the grid at the size in use, in the colors of the
/// theme in use: the dialog covers most of the window.
fn preview(cx: &App) -> ObservedElement<Stateful<Div>> {
    let tokens = tokens(cx);
    let mono = code_font(cx);
    let line = px(editor_line(cx));
    let (fg, kw, op, string) = (tokens.fg, tokens.kw, tokens.op, tokens.str);
    let code: [&[(&str, u32)]; 3] = [
        &[("select", kw), (" o.id, o.status, o.amount", fg)],
        &[("from", kw), (" orders o", fg)],
        &[
            ("where", kw),
            (" o.status ", fg),
            ("=", op),
            (" ", fg),
            ("'paid'", string),
            (";", fg),
        ],
    ];
    let editor = v_flex()
        .py(px(6.))
        .bg(color(tokens.bg))
        .font_family(mono.clone())
        .text_size(px(code_text(cx)))
        .children(code.into_iter().enumerate().map(|(ix, parts)| {
            h_flex()
                .id(("preview-line", ix))
                .test_support()
                .h(line)
                .line_height(line)
                .child(
                    div()
                        .w(px(36.))
                        .flex_none()
                        .pr(px(10.))
                        .text_right()
                        .text_color(color(tokens.fg2))
                        .child((ix + 1).to_string()),
                )
                .children(parts.iter().map(|(text, token)| {
                    div()
                        .whitespace_nowrap()
                        .text_color(color(*token))
                        .child(SharedString::from(*text))
                }))
        }));
    let row = px(grid_row(cx));
    let cell = |text: SharedString, right: bool| {
        div()
            .flex_1()
            .min_w_0()
            .px(px(8.))
            .truncate()
            .when(right, |cell| cell.text_right())
            .child(text)
    };
    let number = |ix: usize| {
        div()
            .w(px(36.))
            .flex_none()
            .pr(px(8.))
            .text_right()
            .text_size(px(TEXT_XS))
            .text_color(color(tokens.fg2))
            .child(ix.to_string())
    };
    let header = h_flex()
        .h(px(36.))
        .bg(color(tokens.panel))
        .border_t_1()
        .border_color(color(tokens.line))
        .text_size(px(TEXT_SM))
        .child(div().w(px(36.)).flex_none())
        .children(
            [("id", "bigint"), ("status", "text"), ("amount", "numeric")].map(|(name, kind)| {
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .px(px(8.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(name)),
                    )
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_size(px(TEXT_XS))
                            .text_color(color(tokens.fg2))
                            .child(SharedString::from(kind)),
                    )
            }),
        );
    let rows = [("100231", "64.50"), ("100233", "284.25")]
        .into_iter()
        .enumerate()
        .map(|(ix, (id, amount))| {
            h_flex()
                .id(("preview-row", ix))
                .test_support()
                .h(row)
                .border_t_1()
                .border_color(color(tokens.grid))
                .font_family(mono.clone())
                .text_size(px(code_text_sm(cx)))
                .child(number(ix + 1))
                .child(cell(id.into(), true))
                .child(cell("paid".into(), false))
                .child(cell(amount.into(), true))
        });
    div()
        .id("settings-preview")
        .test_support()
        .border_1()
        .border_color(color(tokens.line))
        .overflow_hidden()
        .child(editor)
        .child(v_flex().bg(color(tokens.bg)).child(header).children(rows))
}

fn shortcut_row(
    ix: usize,
    shortcut: &shortcuts::Shortcut,
    found: &Found,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let tokens = tokens(cx);
    let mark = color(tokens.sel_strong);
    let name = shortcut.name();
    let name_text = match &found.name {
        Some(range) => StyledText::new(name.clone())
            .with_highlights([(
                range.clone(),
                HighlightStyle {
                    background_color: Some(mark),
                    ..Default::default()
                },
            )])
            .into_any_element(),
        None => name.clone().into_any_element(),
    };
    let shown = shortcut.shown_keys();
    let joiner: SharedString = match shortcut.join {
        Join::Or => t!("settings.or").into(),
        Join::To => t!("settings.to").into(),
    };
    let keys_text = shown
        .iter()
        .map(|key| shortcuts::label(key))
        .collect::<Vec<_>>()
        .join(&format!(" {joiner} "));
    let mut keys = h_flex()
        .flex_none()
        .gap(px(6.))
        .text_size(px(TEXT_SM))
        .text_color(color(tokens.fg2));
    for (at, key) in shown.iter().enumerate() {
        if at > 0 {
            keys = keys.child(joiner.clone());
        }
        let marked: &[&str] = found
            .keys
            .iter()
            .find(|(found, _)| found == key)
            .map(|(_, glyphs)| glyphs.as_slice())
            .unwrap_or_default();
        keys =
            keys.child(
                h_flex()
                    .h(px(20.))
                    .min_w(px(22.))
                    .px(px(5.))
                    .justify_center()
                    .border_1()
                    .border_color(color(tokens.edge))
                    .bg(color(tokens.bg))
                    .text_color(color(tokens.fg))
                    .children(shortcuts::parts(key).into_iter().enumerate().flat_map(
                        |(at, part)| {
                            let plus = (at > 0 && shortcuts::SYSTEM == shortcuts::System::Linux)
                                .then(|| div().child("+"));
                            plus.into_iter().chain(Some(
                                div()
                                    .when(marked.contains(&part), |div| div.bg(mark))
                                    .child(part),
                            ))
                        },
                    )),
            );
    }
    ui::list::row(("shortcut", ix), false, cx)
        .test_support()
        .aria_label(name)
        .aria_description(SharedString::from(keys_text))
        .child(div().min_w_0().truncate().child(name_text))
        .child(div().flex_1())
        .child(keys)
}

impl Render for SettingsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _doing = watchdog::doing("render the settings dialog");
        let tokens = tokens(cx);
        let scrolling =
            |page: Div| dialog::scrolling("settings-page-body", &self.page_scroll, page).flex_1();
        let filling = |page: AnyElement| div().flex_1().min_h_0().child(page);
        let page = match self.page {
            Page::Appearance => scrolling(self.appearance(cx)),
            Page::Editor => scrolling(self.editor(cx)),
            Page::Shortcuts => filling(self.shortcuts(cx).into_any_element()),
            Page::Environments => filling(self.environments.clone().into_any_element()),
        };
        let delete = if self.page == Page::Environments {
            self.environments
                .update(cx, |page, cx| page.delete_overlay(cx))
        } else {
            None
        };
        let failure = self
            .failure
            .clone()
            .map(|text| ui::message::plain("settings-message", Tone::Err, text, cx));
        dialog::panel("settings-dialog-panel", WIDTH, cx)
            .max_h(dialog::max_height(window, cx))
            .key_context(dialog::CONTEXT)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.done(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .test_support()
            .child(dialog::heading().child(t!("settings.title")))
            .child(
                h_flex()
                    .id("settings-body")
                    .test_support()
                    .mt(px(12.))
                    .h(px(PAGE_HEIGHT))
                    .min_h_0()
                    .items_stretch()
                    .border_t_1()
                    .border_color(color(tokens.line))
                    .child(self.nav(cx))
                    .child(
                        v_flex()
                            .id("settings-content")
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .overflow_hidden()
                            .child(page)
                            .children(
                                failure.map(|message| div().px(px(20.)).py(px(12.)).child(message)),
                            ),
                    ),
            )
            .child(
                dialog::footer(cx).child(div().flex_1()).child(
                    ui::button::button(
                        "settings-done",
                        None,
                        t!("settings.done"),
                        Look::Primary,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.done(window, cx))),
                ),
            )
            .children(delete)
            .focus_trap("settings-dialog", &self.focus)
    }
}
