//! The menu row of Linux: the top row of the window, which is also its title bar. The menus of
//! [`menu_bar::lists`] on the left, the window's buttons on the right in the order GNOME sets, the
//! empty middle moves the window.
//!
//! The menus are the app's own (`ui::menu`), so an item is greyed out where the place the menu was
//! opened from does not take its command, as macOS greys it out: the window binds a command only
//! while it does something. Holding Alt underlines the first letter of each name; Alt and that
//! letter open the menu, F10 the first one.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{TitleBar, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::menu_bar::{Line, List};
use crate::theme::{TEXT, color, tokens};
use crate::ui::menu::{self as menu, Menu, MenuItem, MenuState};
use crate::ui::{CloseSub, OpenSub};

actions!(
    menu_row,
    [
        FileMenu,
        EditMenu,
        ViewMenu,
        QueryMenu,
        ConnectionMenu,
        WindowMenu,
        HelpMenu,
        FirstMenu
    ]
);

/// As high as the status bar.
pub const HEIGHT: f32 = 28.;

/// As wide as the other menus of the bar.
const MENU_WIDTH: f32 = 250.;

/// Whether the window draws the menus: on Linux, or in a test that turns the row on.
pub struct InWindow(pub bool);

impl Global for InWindow {}

pub fn in_window(cx: &App) -> bool {
    cx.try_global::<InWindow>()
        .map_or(cfg!(target_os = "linux"), |row| row.0)
}

/// Alt and the first letter of a menu's name, in the order of the menus, and F10. The app has no
/// other Alt and letter, so these take no key from it.
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("alt-f", FileMenu, None),
        KeyBinding::new("alt-e", EditMenu, None),
        KeyBinding::new("alt-v", ViewMenu, None),
        KeyBinding::new("alt-q", QueryMenu, None),
        KeyBinding::new("alt-c", ConnectionMenu, None),
        KeyBinding::new("alt-w", WindowMenu, None),
        KeyBinding::new("alt-h", HelpMenu, None),
        KeyBinding::new("f10", FirstMenu, None),
    ]
}

type Handler = Rc<dyn Fn(&mut Window, &mut App)>;

/// The open menu, if any, and whether Alt is held.
#[derive(Default)]
pub struct MenuRow {
    open: Option<Open>,
    alt: bool,
}

struct Open {
    at: usize,
    state: Entity<MenuState>,
}

impl MenuRow {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Alt is held: the first letters of the names are underlined.
    pub fn underlined(&self) -> bool {
        self.alt
    }

    /// Where the commands of the open menu go: the place that had the focus when it opened.
    pub fn target(&self, cx: &App) -> Option<FocusHandle> {
        let open = self.open.as_ref()?;
        open.state.read(cx).previous().cloned()
    }

    /// Opens the menu `at`, in place of the one open. Opened by keys, its first item that does
    /// something is picked.
    pub fn open(&mut self, at: usize, keys: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = self.open.take() {
            menu::restore_focus(&open.state, window, cx);
        }
        let state = menu::open_filtered(false, keys.then_some(0), window, cx);
        self.open = Some(Open { at, state });
        cx.notify();
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = self.open.take() {
            menu::restore_focus(&open.state, window, cx);
            cx.notify();
        }
    }

    /// F10: the first menu, or none when one is open.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_some() {
            self.close(window, cx);
        } else {
            self.open(0, true, window, cx);
        }
    }

    /// ← and →: the menu beside the open one, round the row.
    fn step(&mut self, forward: bool, count: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.open.as_ref().map(|open| open.at) else {
            return;
        };
        let next = if forward {
            (at + 1) % count
        } else {
            (at + count - 1) % count
        };
        self.open(next, true, window, cx);
    }

    /// A press on the name of menu `at`: it opens, or closes when it is the one open.
    fn press(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.open.as_ref().map(|open| open.at) {
            Some(open) if open == at => self.close(window, cx),
            _ => self.open(at, false, window, cx),
        }
    }

    /// The pointer on the name of menu `at` while another is open: that one opens.
    fn hover(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.as_ref().is_some_and(|open| open.at != at) {
            self.open(at, false, window, cx);
        }
    }

    /// Alt alone, with no other modifier: the first letters are underlined.
    pub fn set_modifiers(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        let alt = modifiers.alt && !modifiers.control && !modifiers.platform && !modifiers.shift;
        if alt != self.alt {
            self.alt = alt;
            cx.notify();
        }
    }
}

/// The keys that open the menus, on the element that holds the window's focus.
pub fn keys<E: InteractiveElement>(element: E, row: &Entity<MenuRow>) -> E {
    macro_rules! opens {
        ($element:expr, $action:ty, $at:expr) => {{
            let row = row.clone();
            $element.on_action(move |_: &$action, window, cx| {
                row.update(cx, |row, cx| row.open($at, true, window, cx))
            })
        }};
    }
    let element = opens!(element, FileMenu, 0);
    let element = opens!(element, EditMenu, 1);
    let element = opens!(element, ViewMenu, 2);
    let element = opens!(element, QueryMenu, 3);
    let element = opens!(element, ConnectionMenu, 4);
    let element = opens!(element, WindowMenu, 5);
    let element = opens!(element, HelpMenu, 6);
    let row = row.clone();
    element.on_action(move |_: &FirstMenu, window, cx| {
        row.update(cx, |row, cx| row.toggle(window, cx))
    })
}

/// The row: the names of `lists`, the open menu under its name, the window's buttons. `close`
/// is the window's close button.
#[derive(IntoElement)]
pub struct Row {
    row: Entity<MenuRow>,
    lists: Vec<List>,
    close: Handler,
}

impl Row {
    pub fn new(
        row: &Entity<MenuRow>,
        lists: Vec<List>,
        close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            row: row.clone(),
            lists,
            close: Rc::new(close),
        }
    }
}

impl RenderOnce for Row {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = tokens(cx);
        let state = self.row.read(cx);
        let open = state
            .open
            .as_ref()
            .map(|open| (open.at, open.state.clone()));
        let alt = state.alt;
        let target = state.target(cx);
        let count = self.lists.len();
        let row = self.row.clone();
        let names = self.lists.into_iter().enumerate().map(|(at, list)| {
            let menu = open
                .as_ref()
                .filter(|(open, _)| *open == at)
                .map(|(_, state)| panel(list.lines, state, &row, target.as_ref(), window, cx));
            let on = menu.is_some();
            let name = list.name;
            let letter = name.chars().next().map_or(0, char::len_utf8);
            let underline = HighlightStyle {
                underline: Some(UnderlineStyle {
                    thickness: px(1.),
                    color: None,
                    wavy: false,
                }),
                ..Default::default()
            };
            let text = StyledText::new(name.clone())
                .with_highlights(alt.then_some((0..letter, underline)));
            let pressed = row.clone();
            let hovered = row.clone();
            div()
                .relative()
                .h_full()
                .child(
                    BaseButton::new(("menu-name", at))
                        .focusable(false)
                        .accessibility_label(name)
                        .aria_selected(on)
                        .h_full()
                        .px(px(8.))
                        .text_size(px(TEXT))
                        .occlude()
                        .when(on, |name| {
                            name.bg(color(tokens.accent))
                                .text_color(color(tokens.accent_fg))
                        })
                        .when(!on, |name| {
                            name.text_color(color(tokens.fg))
                                .hover(|style| style.bg(color(tokens.hover)))
                        })
                        // Before the open menu's own press outside it, which would close it
                        // and let this press open it again.
                        .capture_any_mouse_down(move |event, window, cx| {
                            if event.button != MouseButton::Left {
                                return;
                            }
                            let was_open = pressed.read(cx).is_open();
                            pressed.update(cx, |row, cx| row.press(at, window, cx));
                            if was_open {
                                cx.stop_propagation();
                            }
                        })
                        .on_hover(move |on, window, cx| {
                            if *on {
                                hovered.update(cx, |row, cx| row.hover(at, window, cx));
                            }
                        })
                        .child(text),
                )
                .children(menu.map(menu::under))
        });
        let forward = self.row.clone();
        let back = self.row.clone();
        let close = self.close.clone();
        TitleBar::new()
            .h(px(HEIGHT))
            .pl(px(6.))
            .bg(color(tokens.chrome))
            .border_color(color(tokens.line))
            .on_close_window(move |_, window, cx| close(window, cx))
            .child(
                h_flex()
                    .id("menu-row")
                    .h_full()
                    .capture_action(move |_: &OpenSub, window, cx| {
                        forward.update(cx, |row, cx| row.step(true, count, window, cx));
                        cx.stop_propagation();
                    })
                    .capture_action(move |_: &CloseSub, window, cx| {
                        back.update(cx, |row, cx| row.step(false, count, window, cx));
                        cx.stop_propagation();
                    })
                    .children(names),
            )
    }
}

/// The open menu: its items greyed out where `target` does not take their command.
fn panel(
    lines: Vec<Line>,
    state: &Entity<MenuState>,
    row: &Entity<MenuRow>,
    target: Option<&FocusHandle>,
    window: &Window,
    cx: &App,
) -> Menu {
    let available = |action: &dyn Action| match target {
        Some(target) => window.is_action_available_in(action, target),
        None => window.is_action_available(action, cx),
    };
    let mut items = Vec::new();
    let mut rule = false;
    for line in lines {
        let item = match line {
            Line::Item(item) => item,
            Line::Rule => {
                rule = true;
                continue;
            }
            Line::Os(..) => continue,
        };
        let mut row_item = MenuItem::new(SharedString::from(item.action.name()), item.name.clone())
            .disabled(!available(item.action.as_ref()))
            .strong(item.is_heading())
            .rule_before(std::mem::take(&mut rule));
        if let Some(checked) = item.checked {
            row_item = row_item.checked(checked);
        }
        if let Some(key) = item.key() {
            row_item = row_item.keys(crate::shortcuts::label(key));
        }
        let action = item.action;
        items.push(
            row_item.on_choose(move |window, cx| window.dispatch_action(action.boxed_clone(), cx)),
        );
    }
    let row = row.clone();
    Menu::new("menu-row-menu", state, MENU_WIDTH, move |window, cx| {
        row.update(cx, |row, cx| row.close(window, cx))
    })
    .full()
    .items(items)
}

/// The toolbar under the row keeps what it did as the title bar: its empty spots move the window, a
/// double click zooms it, a right click opens GNOME's window menu. Its controls keep their presses
/// (`ui::button::in_title_bar`).
pub fn toolbar(
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + ParentElement + Styled + use<> {
    let moving = window
        .use_keyed_state("toolbar-moves", cx, |_, _| Rc::new(Cell::new(false)))
        .read(cx)
        .clone();
    let client = matches!(window.window_decorations(), Decorations::Client { .. });
    let (down, up, out, drag) = (moving.clone(), moving.clone(), moving.clone(), moving);
    h_flex()
        .id("toolbar")
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .pl(px(12.))
        .border_b_1()
        .on_click(|event, window, _| {
            if event.click_count() == 2 {
                window.zoom_window();
            }
        })
        .on_mouse_down(MouseButton::Left, move |_, window, _| {
            down.set(!window.default_prevented())
        })
        .on_mouse_up(MouseButton::Left, move |_, _, _| up.set(false))
        .on_mouse_down_out(move |_, _, _| out.set(false))
        .on_mouse_move(move |event, window, cx| {
            if event.pressed_button != Some(MouseButton::Left) {
                drag.set(false);
            } else if drag.replace(false) {
                cx.stop_active_drag(window);
                window.start_window_move();
            }
        })
        .when(client, |bar| {
            bar.on_mouse_down(MouseButton::Right, |event, window, _| {
                window.show_window_menu(event.position)
            })
        })
        .test_support()
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::input::Redo;
    use gpui_kit::{Action as _, KeyBinding, KeyContext, Keymap, Keystroke, NoAction};

    use super::bindings;
    use crate::ShowHistory;
    use crate::menu_bar::{Shown, lists};
    use crate::shortcuts::{SHORTCUTS, System, bound_in};

    fn keystrokes(key: &'static str) -> String {
        format!("{:?}", KeyBinding::new(key, NoAction, None).keystrokes())
    }

    /// Alt and the first letter of each menu open it, in the order of the row; F10 the first.
    #[test]
    fn alt_and_the_first_letter_open_each_menu() {
        let mut keys: Vec<String> = lists(&Shown::default(), System::Linux)
            .iter()
            .map(|list| {
                let letter = list.name.chars().next().unwrap().to_ascii_lowercase();
                keystrokes(format!("alt-{letter}").leak())
            })
            .collect();
        keys.push(keystrokes("f10"));
        let bound: Vec<String> = bindings()
            .iter()
            .map(|binding| format!("{:?}", binding.keystrokes()))
            .collect();
        assert_eq!(bound, keys);
        let actions: Vec<&str> = bindings()
            .iter()
            .map(|binding| binding.action().name())
            .collect();
        assert_eq!(
            actions,
            [
                "menu_row::FileMenu",
                "menu_row::EditMenu",
                "menu_row::ViewMenu",
                "menu_row::QueryMenu",
                "menu_row::ConnectionMenu",
                "menu_row::WindowMenu",
                "menu_row::HelpMenu",
                "menu_row::FirstMenu",
            ]
        );
    }

    /// No key of the table is one of the row's on Linux: Format SQL is Alt+Shift+F, not Alt+F.
    #[test]
    fn the_row_takes_no_key_of_the_table() {
        let row: Vec<String> = bindings()
            .iter()
            .map(|binding| format!("{:?}", binding.keystrokes()))
            .collect();
        for shortcut in SHORTCUTS {
            for key in shortcut.keys() {
                let linux = keystrokes(bound_in(key, System::Linux).leak());
                assert!(!row.contains(&linux), "{key} is a key of the menu row");
            }
        }
    }

    /// In a text field of Linux, Ctrl+Y is History, as everywhere else, and Redo is Ctrl+Shift+Z,
    /// as the Edit menu writes it. The components bind Ctrl+Y to Redo in their fields on Linux,
    /// before the app binds its keys.
    #[test]
    fn ctrl_y_is_history_and_redo_is_ctrl_shift_z_in_a_field() {
        let mut keys = vec![
            KeyBinding::new("ctrl-y", Redo, Some("Input")),
            KeyBinding::new(bound_in("cmd-y", System::Linux).leak(), ShowHistory, None),
        ];
        keys.extend(crate::linux_keys());
        let keymap = Keymap::new(keys);
        let field = [
            KeyContext::parse("Workspace").unwrap(),
            KeyContext::parse("Input").unwrap(),
        ];
        let first = |key: &'static str| {
            let (bindings, _) =
                keymap.bindings_for_input(&[Keystroke::parse(key).unwrap()], &field);
            bindings
                .first()
                .map(|binding| binding.action().name())
                .unwrap_or_default()
        };
        assert_eq!(first("ctrl-y"), ShowHistory.name());
        assert_eq!(first("ctrl-shift-z"), Redo.name());
    }
}
