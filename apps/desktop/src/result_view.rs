//! The result area of the active tab: the Result tabs and Messages, the message of a state, the
//! grid, and the line under it.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input;
use gpui_kit::component::table::DataTable;
use gpui_kit::component::{
    FocusableExt as _, Icon, Selectable as _, Sizable as _, Size, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_engine::RunState;
use qd_store::ResultsState;
use rust_i18n::t;

use crate::documents_tab::DocumentsView;
use crate::edit;
use crate::export_file::Exporting;
use crate::grid::{Edge, LinkedCol, ResultGrid};
use crate::key_links::{Links, Way, Ways};
use crate::order::Direction;
use crate::result::{self, Icon as MessageIcon, Line, Phase, Results, Shown, Slot};
use crate::result_find::ResultFind;
use crate::tab::QueryTab;
use crate::theme::{self, BAR_HEIGHT, HIT, ICON, ICON_SM, TEXT, TEXT_SM, color, tokens};
use crate::ui;
use crate::ui::Tone;
use crate::ui::button::Look;
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::tooltip::Tooltip;
use crate::window::MainWindow;
use crate::{
    AddRow, ClearSelection, CopyCells, DeleteRow, DuplicateRow, EditCell, ExtendDown, ExtendLeft,
    ExtendRight, ExtendUp, Find, FindNext, FindPrevious, FollowForeignKey, ReplaceAll, SaveFile,
    SelectAllRows, SetNull, ShowReplace, UndoEdit,
};

/// The key context of the grid: `Cmd+C` copies from it; `Enter` edits the selected cell and
/// `Cmd+Shift+N` sets it to NULL.
pub const GRID_CONTEXT: &str = "QdGrid";

/// The results are never lower than their bar, a row of column names, two rows and the line under
/// them: 32 + 36 + 44 + 28.
pub const RESULTS_MIN: f32 = 140.;
/// Hidden, only the bar is left, its top line included.
const BAR: f32 = 32.;
/// The least of a grid that has no bar over it, and of one line that says something of it.
pub const GRID_MIN: f32 = RESULTS_MIN - BAR;
pub const MESSAGE: f32 = 33.;
/// The strip of the sort and the filter over the grid.
const STRIP: f32 = 36.;

/// The least the results take: with Find open, its bar too, and the strip of a sort or a filter.
pub fn results_min(tab: Option<&Entity<QueryTab>>, cx: &App) -> Pixels {
    let find = tab
        .and_then(|tab| tab.read(cx).shown_find(cx))
        .map_or(px(0.), |find| find.read(cx).height());
    let arranged = tab
        .and_then(|tab| tab.read(cx).shown_table())
        .is_some_and(|table| table.read(cx).delegate().arranged());
    px(RESULTS_MIN) + find + if arranged { px(STRIP) } else { px(0.) }
}

/// Whether the result area ends with the line under the grid: a Result tab shown, or none yet.
pub fn has_footer(state: ResultsState, shown: Option<Shown>) -> bool {
    state != ResultsState::Hidden && shown != Some(Shown::Messages)
}

/// `state` Hidden leaves only the bar with its tabs, at the bottom. Without `bar`, as in Data of a
/// table tab, the result shown takes the whole area. `panel` is the value panel and where to keep
/// the width it shares with the grid, while it is open; it goes beside a grid only.
#[allow(clippy::too_many_arguments)]
pub fn render(
    tab: &Entity<QueryTab>,
    first_run: bool,
    state: ResultsState,
    bar: bool,
    focus: &FocusHandle,
    menu: Option<GridMenu>,
    result_menu: Option<(u64, Point<Pixels>, &Entity<MenuState>)>,
    panel_open: bool,
    panel: Option<Panel>,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let tokens = tokens(cx);
    let show_bar = bar;
    let running = tab.read(cx).is_running();
    let results = tab.read(cx).results();
    let shown = results.shown;

    let mut header = h_flex()
        .id("result-tabs")
        .flex_1()
        .min_w_0()
        .h_full()
        .gap(px(4.))
        .overflow_x_scroll();
    for slot in &results.slots {
        let on = shown == Some(Shown::Slot(slot.id));
        header = header.child(slot_tab(tab, slot, on, !running, result_menu.is_some(), cx));
    }
    let hidden = state == ResultsState::Hidden;
    let messages_on = shown == Some(Shown::Messages);
    let messages: SharedString = t!("result.messages").into();
    header = header.child(
        segment("messages-tab", messages.clone(), messages_on, cx)
            .when(results.error, |this| {
                this.child(
                    div()
                        .id("messages-error")
                        .size(px(6.))
                        .rounded_full()
                        .bg(color(tokens.err))
                        .test_support(),
                )
            })
            .on_click({
                let tab = tab.clone();
                cx.listener(move |this, _, _, cx| {
                    this.reveal_results(cx);
                    tab.update(cx, |tab, cx| tab.show(Shown::Messages, cx))
                })
            })
            .test_support()
            .aria_label(messages)
            .aria_selected(messages_on),
    );
    let progress = progress(results, cx);

    let grid_shown = results
        .shown_slot()
        .is_some_and(|slot| matches!(slot.phase, Phase::Run(_)) && slot.table.is_some());
    // Only a Result tab has the line under it; Messages says everything in its log.
    let (message, body, footer) = match shown {
        Some(Shown::Slot(id)) => match results.slot(id) {
            Some(slot) => slot_parts(tab, slot, menu, cx),
            None => (None, empty(first_run, cx), Some(Footer::line(Vec::new()))),
        },
        Some(Shown::Messages) => (None, messages_body(tab, results, cx), None),
        None => (None, empty(first_run, cx), Some(Footer::line(Vec::new()))),
    };

    let bar = h_flex()
        .id("result-bar")
        .flex_none()
        .px(px(8.))
        .gap(px(8.))
        .bg(color(tokens.panel))
        .test_support()
        .child(header)
        .children(progress)
        .child(layout_buttons(state, panel_open, cx))
        .children(
            result_menu
                .map(|(slot, position, state)| self::result_menu(slot, position, state, tab, cx)),
        );
    if hidden {
        return v_flex()
            .id("results")
            .track_focus(focus)
            .on_mouse_down(MouseButton::Left, keep_focus)
            .h(px(BAR))
            .flex_none()
            .border_t_1()
            .border_color(color(tokens.line))
            .test_support()
            .child(bar.flex_1())
            .into_any_element();
    }

    let area = v_flex()
        .id("results")
        .track_focus(focus)
        .on_mouse_down(MouseButton::Left, keep_focus)
        .flex_1()
        .min_h(results_min(Some(tab), cx))
        .when(show_bar, |this| {
            this.border_t_1()
                .border_color(color(tokens.line))
                .child(bar.h(px(32.)).border_b_1().border_color(color(tokens.line)))
        })
        .test_support();
    let strip = results
        .shown_slot()
        .filter(|_| grid_shown)
        .and_then(|slot| slot.table.as_ref())
        .and_then(|table| strip(table, cx));
    let page = Page {
        find: tab.read(cx).shown_find(cx),
        message,
        strip,
        body,
        panel: panel.filter(|_| grid_shown),
        note: None,
        footer,
    };
    page.fill(area, cx).into_any_element()
}

/// The value panel beside a grid, and the width of the row of both as drawn.
pub(crate) type Panel = (AnyElement, Rc<Cell<Pixels>>);

/// The parts of a grid's area, from its top: Find, what is said of the rows, their sort and
/// filter, the grid with the value panel beside it, a note that must not move the grid as it comes
/// and goes, and the line under it.
pub(crate) struct Page {
    pub find: Option<Entity<ResultFind>>,
    pub message: Option<AnyElement>,
    pub strip: Option<AnyElement>,
    pub body: AnyElement,
    pub panel: Option<Panel>,
    pub note: Option<AnyElement>,
    pub footer: Option<Footer>,
}

impl Page {
    pub fn fill<E: ParentElement>(self, area: E, cx: &Context<MainWindow>) -> E {
        let find = self.find.map(|find| {
            // `⌘C` in the field with no text selected copies the cell Find is at.
            div()
                .flex_none()
                .capture_action(cx.listener({
                    let find = find.clone();
                    move |this, _: &input::Copy, _, cx| {
                        if find.read(cx).query().read(cx).selected_range().is_empty() {
                            this.copy(cx);
                            cx.stop_propagation();
                        }
                    }
                }))
                .child(find)
        });
        let row = h_flex()
            .id("result-body")
            .test_support()
            .relative()
            .flex_1()
            .min_h_0()
            .items_stretch()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .bg(color(tokens(cx).bg))
                    .child(self.body),
            )
            .when_some(self.panel, |row, (panel, drawn)| {
                row.child(panel).child(
                    canvas(
                        |_, _, _| {},
                        move |area, _, window, cx| {
                            let width = area.size.width;
                            if drawn.replace(width) != width {
                                // What follows the width, like the bytes on a line, was drawn for
                                // the old one, and nothing else may draw the window again.
                                let view = window.current_view();
                                window.defer(cx, move |_, cx| cx.notify(view));
                            }
                        },
                    )
                    .absolute()
                    .size_full(),
                )
            });
        area.children(find)
            .children(self.message)
            .children(self.strip)
            .child(row)
            .children(self.note.map(|note| {
                let line = color(tokens(cx).line);
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(line)
                    .child(note)
            }))
            .children(self.footer.map(|footer| footer.line_under(cx)))
    }
}

/// The results take the focus only from an editor going out of sight. A click in them leaves it
/// where it was, as before they could hold it: in the editor after a click on a Result tab. The
/// grid, under them, still takes it first.
fn keep_focus(_: &MouseDownEvent, window: &mut Window, _: &mut App) {
    window.prevent_default();
}

/// The spinner and what the run is doing, while it runs: on the result bar, and on the strip of
/// Data, which has no bar.
pub fn progress(results: &Results, cx: &App) -> Option<impl IntoElement + use<>> {
    let tokens = tokens(cx);
    results.progress.as_ref().map(|progress| {
        let text = progress.text();
        ui::spinner::waiting(text.clone(), cx)
            .id("run-progress")
            .flex_none()
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg2))
            .test_support()
            .aria_label(text)
    })
}

/// Value Panel, lit while the panel is open.
pub fn value_panel_button(panel_open: bool, cx: &Context<MainWindow>) -> impl IntoElement {
    let panel: SharedString = t!("value.panel").into();
    ui::tooltip::around(
        "value-panel-tip",
        ui::button::icon_button(
            "value-panel-button",
            IconName::PanelRight,
            ICON,
            panel.clone(),
        )
        .ghost()
        .toggled(panel_open)
        .selected(panel_open)
        .on_click(cx.listener(|this, _, window, cx| this.toggle_value_panel(window, cx))),
        Tooltip::new("value-panel-tooltip", panel).keys("space"),
    )
}

/// Value Panel, Hide Results and Maximize Results at the end of the bar. The one whose state is on
/// is lit; the last two say how to go back.
fn layout_buttons(
    state: ResultsState,
    panel_open: bool,
    cx: &Context<MainWindow>,
) -> impl IntoElement {
    let hidden = state == ResultsState::Hidden;
    let maximized = state == ResultsState::Maximized;
    let (hide_icon, hide): (_, SharedString) = if hidden {
        (IconName::PanelBottomOpen, t!("result.show").into())
    } else {
        (IconName::PanelBottomClose, t!("result.hide").into())
    };
    let (maximize_icon, maximize): (_, SharedString) = if maximized {
        (IconName::Minimize2, t!("result.restore").into())
    } else {
        (IconName::Maximize2, t!("result.maximize").into())
    };
    h_flex()
        .flex_none()
        .gap(px(2.))
        .child(value_panel_button(panel_open, cx))
        .child(ui::tooltip::around(
            "hide-results-tip",
            ui::button::icon_button("hide-results", hide_icon, ICON, hide.clone())
                .ghost()
                .toggled(hidden)
                .selected(hidden)
                .on_click(cx.listener(|this, _, window, cx| this.hide_results(window, cx))),
            Tooltip::new("hide-results-tooltip", hide).keys("cmd-j"),
        ))
        .child(ui::tooltip::around(
            "maximize-results-tip",
            ui::button::icon_button("maximize-results", maximize_icon, ICON, maximize.clone())
                .ghost()
                .toggled(maximized)
                .selected(maximized)
                .on_click(cx.listener(|this, _, window, cx| this.maximize_results(window, cx))),
            Tooltip::new("maximize-results-tooltip", maximize).keys("cmd-shift-j"),
        ))
}

/// The bar's border takes a pixel of its 32, so a tab fills what is left.
fn segment(id: impl Into<ElementId>, label: SharedString, on: bool, cx: &App) -> Stateful<Div> {
    ui::tabs::tab(id, on, 32., cx).h_full().child(label)
}

/// A Result tab: its title, cut when long, and the head of its statement on hover; × to close it.
/// Pinned, the pin goes before the title and the time it ran after. On hover a button pins or
/// unpins it; the right button opens its menu, and no tooltip covers the menu while it is open.
fn slot_tab(
    tab: &Entity<QueryTab>,
    slot: &Slot,
    on: bool,
    closable: bool,
    menu_open: bool,
    cx: &Context<MainWindow>,
) -> impl IntoElement {
    let tokens = tokens(cx);
    let id = slot.id;
    let title = slot.title();
    let head = slot.source.head(tab.read(cx).kind());
    let close: SharedString = t!("result.close", name = title).into();
    let pinned = slot.pinned.is_some();
    let hover: SharedString = format!("result-tab-{id}").into();
    let tooltip = match &slot.name {
        Some(name) => Tooltip::new(("result-tab-tooltip", id as usize), name.clone())
            .bold(name.len())
            .line(head),
        None => Tooltip::new(("result-tab-tooltip", id as usize), head),
    };
    let (pin_icon, pin_label): (_, SharedString) = if pinned {
        (IconName::PinOff, t!("result.unpin").into())
    } else {
        (IconName::Pin, t!("result.pin").into())
    };
    let tab_button = |button: BaseButton| {
        button
            .focusable(false)
            .size(px(HIT))
            .flex_none()
            .text_color(color(tokens.fg2))
            .hover(|style| style.bg(color(tokens.hover)))
    };
    ui::tabs::tab(("result-tab", id as usize), on, 32., cx)
        .h_full()
        .gap(px(4.))
        .group(hover.clone())
        .when(pinned, |this| {
            this.child(
                div()
                    .id(("result-pinned", id as usize))
                    .flex_none()
                    .text_color(color(tokens.fg2))
                    .test_support()
                    .aria_label(SharedString::from(t!("result.pinned")))
                    .child(Icon::new(IconName::Pin).size(px(ICON_SM))),
            )
        })
        .child(slot.tab_title())
        .when(pinned, |this| {
            this.child(
                div()
                    .id(("result-ran-at", id as usize))
                    .flex_none()
                    .text_color(color(tokens.fg2))
                    .font_weight(FontWeight::NORMAL)
                    .test_support()
                    .aria_label(slot.ran_at.clone())
                    .child(slot.ran_at.clone()),
            )
        })
        .when(!menu_open, |this| this.tooltip(tooltip.code().build()))
        .on_click({
            let tab = tab.clone();
            cx.listener(move |this, _, _, cx| {
                this.reveal_results(cx);
                tab.update(cx, |tab, cx| tab.show(Shown::Slot(id), cx))
            })
        })
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                window.prevent_default();
                this.open_result_menu(id, event.position, window, cx)
            }),
        )
        .child(
            tab_button(BaseButton::new(("pin-result", id as usize)))
                .accessibility_label(pin_label.clone())
                .tooltip(Tooltip::new(("pin-result-tooltip", id as usize), pin_label).build())
                .invisible()
                .group_hover(hover, |style| style.visible())
                .child(Icon::new(pin_icon).size(px(ICON_SM)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.pin_result(id, !pinned, cx)
                })),
        )
        .when(closable, |this| {
            this.pr_0().child(
                tab_button(BaseButton::new(("close-result", id as usize)))
                    .accessibility_label(close.clone())
                    .tooltip(Tooltip::new(("close-result-tooltip", id as usize), close).build())
                    .child(Icon::new(IconName::Close).size(px(ICON_SM)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_result(id, window, cx)
                    })),
            )
        })
        .test_support()
        .aria_label(title)
        .aria_selected(on)
        .when(pinned, |this| this.aria_description("pinned"))
}

/// Pin Result or Unpin Result, Close Result, Close Other Results of a Result tab. Close Other
/// Results leaves the pinned tabs.
pub fn result_menu(
    slot: u64,
    position: Point<Pixels>,
    state: &Entity<MenuState>,
    tab: &Entity<QueryTab>,
    cx: &Context<MainWindow>,
) -> impl IntoElement + use<> {
    let results = tab.read(cx).results();
    let pinned = results.slot(slot).is_some_and(|slot| slot.pinned.is_some());
    let others = results
        .slots
        .iter()
        .any(|other| other.id != slot && other.pinned.is_none());
    let running = tab.read(cx).is_running();
    let pin = if pinned {
        MenuItem::new("result-menu-pin", t!("result.unpin")).icon(IconName::PinOff)
    } else {
        MenuItem::new("result-menu-pin", t!("result.pin")).icon(IconName::Pin)
    };
    let menu = Menu::new(
        "result-menu",
        state,
        220.,
        ui::listen(cx, |this: &mut MainWindow, window, cx| {
            this.close_result_menu(window, cx)
        }),
    )
    .item(
        pin.on_choose(ui::listen(cx, move |this: &mut MainWindow, window, cx| {
            this.close_result_menu(window, cx);
            this.pin_result(slot, !pinned, cx);
        })),
    )
    .item(
        MenuItem::new("result-menu-close", t!("result.close_result"))
            .rule_before(true)
            .disabled(running)
            .on_choose(ui::listen(cx, move |this: &mut MainWindow, window, cx| {
                this.close_result_menu(window, cx);
                this.close_result(slot, window, cx);
            })),
    )
    .item(
        MenuItem::new("result-menu-close-others", t!("result.close_others"))
            .disabled(running || !others)
            .on_choose(ui::listen(cx, move |this: &mut MainWindow, window, cx| {
                this.close_result_menu(window, cx);
                this.close_other_results(slot, window, cx);
            })),
    );
    ui::menu::at(position, menu)
}

/// The rows of a Result tab's menu.
pub const RESULT_MENU_ITEMS: usize = 3;

type Parts = (Option<AnyElement>, AnyElement, Option<Footer>);

/// The line under a Result tab, or the bar of the rows picked that takes its place from two rows.
pub(crate) struct Footer {
    parts: Vec<AnyElement>,
    picked: bool,
}

impl Footer {
    pub fn line(parts: Vec<AnyElement>) -> Self {
        Self {
            parts,
            picked: false,
        }
    }

    /// The bar of the cells or rows picked.
    pub fn picked(parts: Vec<AnyElement>) -> Self {
        Self {
            parts,
            picked: true,
        }
    }

    fn line_under(self, cx: &App) -> AnyElement {
        let tokens = tokens(cx);
        let line = h_flex()
            .id("result-footer")
            .h(px(BAR_HEIGHT))
            .flex_none()
            .border_t_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT_SM))
            .whitespace_nowrap()
            .test_support();
        let line = if self.picked {
            line.pl(px(10.))
                .pr(px(6.))
                .gap(px(8.))
                .bg(color(theme::solid(tokens.sel_strong, tokens.bg)))
                .text_color(color(tokens.fg))
                .aria_description("picked")
        } else {
            line.px(px(10.))
                .gap(px(12.))
                .bg(color(tokens.panel))
                .text_color(color(tokens.fg2))
        };
        line.children(self.parts).into_any_element()
    }
}

/// Nothing has run yet. With no connection at all, how to start, and the button that does.
fn empty(first_run: bool, cx: &App) -> AnyElement {
    let appear: SharedString = t!("result.appear_here").into();
    if !first_run {
        return ui::empty::empty("results-empty", appear, None, cx).into_any_element();
    }
    ui::empty::empty(
        "first-run",
        appear,
        Some(
            t!(
                "result.first_run",
                run = crate::shortcuts::label("cmd-enter")
            )
            .into(),
        ),
        cx,
    )
    .child(
        ui::button::regular(
            "first-run-new-connection",
            Some(IconName::Plus),
            t!("toolbar.new_connection"),
            Look::Plain,
            tokens(cx).bg,
            cx,
        )
        .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::NewConnection), cx)),
    )
    .into_any_element()
}

/// A line or two in the middle of the area.
fn note(id: &'static str, lines: Vec<SharedString>, cx: &App) -> AnyElement {
    let tokens = tokens(cx);
    v_flex()
        .id(id)
        .size_full()
        .items_center()
        .justify_center()
        .px(px(16.))
        .text_size(px(TEXT))
        .line_height(relative(1.5))
        .text_color(color(tokens.fg2))
        .test_support()
        .aria_label(SharedString::from(
            lines
                .iter()
                .map(|line| line.as_ref())
                .collect::<Vec<&str>>()
                .join("\n"),
        ))
        .children(lines)
        .into_any_element()
}

pub(crate) fn small_button(
    id: impl Into<ElementId>,
    icon: Option<IconName>,
    label: SharedString,
    cx: &App,
) -> BaseButton {
    ui::button::keeps_focus(ui::button::small_button(
        id,
        icon,
        label,
        Look::Plain,
        tokens(cx).panel,
        cx,
    ))
}

/// The main button of a bar, with its keys.
fn primary_button(
    id: &'static str,
    label: SharedString,
    keys: &'static str,
    cx: &App,
) -> BaseButton {
    ui::button::keeps_focus(ui::button::small_button(
        id,
        None,
        label,
        Look::Primary,
        tokens(cx).panel,
        cx,
    ))
    .child(ui::label::kbd(crate::shortcuts::label(keys)))
}

fn run_again_button(id: &'static str, slot: u64, cx: &Context<MainWindow>) -> BaseButton {
    small_button(id, Some(IconName::Play), t!("result.run_again").into(), cx)
        .on_click(cx.listener(move |this, _, window, cx| this.run_again(slot, window, cx)))
}

/// A message with a button on the right.
fn message_row(
    id: &'static str,
    tone: Tone,
    icon: MessageIcon,
    text: SharedString,
    detail: Option<SharedString>,
    buttons: Vec<BaseButton>,
    cx: &App,
) -> AnyElement {
    let tokens = tokens(cx);
    let rule = match tone {
        Tone::Ok => tokens.ok,
        Tone::Err => tokens.err,
        Tone::Warn => tokens.warn,
        Tone::Info => tokens.accent,
    };
    let icon = match icon {
        MessageIcon::Done => IconName::CircleCheck,
        MessageIcon::Error => IconName::CircleX,
        MessageIcon::Warn => IconName::TriangleAlert,
        MessageIcon::Memory => IconName::MemoryStick,
        MessageIcon::Clock => IconName::Clock,
        MessageIcon::Info => IconName::Info,
    };
    h_flex()
        .id(id)
        .flex_none()
        .items_start()
        .gap(px(8.))
        .py(px(6.))
        .pl(px(9.))
        .pr(px(10.))
        .border_l(px(3.))
        .border_color(color(rule))
        .bg(color(tokens.bg))
        .text_size(px(TEXT))
        .line_height(relative(1.45))
        .test_support()
        .aria_label(text.clone())
        .child(
            Icon::new(icon)
                .size(px(ICON))
                .mt(px(1.))
                .flex_none()
                .text_color(color(rule)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(text)
                .when_some(detail, |this, detail| {
                    this.child(
                        div()
                            .id("message-detail")
                            .text_color(color(tokens.fg2))
                            .test_support()
                            .aria_label(detail.clone())
                            .child(detail),
                    )
                }),
        )
        .children(buttons)
        .into_any_element()
}

fn slot_parts(
    tab: &Entity<QueryTab>,
    slot: &Slot,
    menu: Option<GridMenu>,
    cx: &Context<MainWindow>,
) -> Parts {
    let shown = slot.table.as_ref().map(|table| table.read(cx).delegate());
    let mut messages: Vec<AnyElement> = Vec::new();
    if let Some(shown) = shown {
        messages.extend(edit_lines(shown, cx));
    }
    if let Some(mut message) = slot.message() {
        let capped = slot
            .status
            .as_ref()
            .is_some_and(|status| matches!(status.state, RunState::CapReached(_)));
        if capped && tab.read(cx).exports_again(slot.id) {
            message.text = format!("{} {}", message.text, t!("result.cap_export")).into();
        }
        let again = message
            .again
            .then(|| run_again_button("message-run-again", slot.id, cx));
        messages.push(message_row(
            "result-message",
            message.tone,
            message.icon,
            message.text,
            None,
            again.into_iter().collect(),
            cx,
        ));
    }
    let message =
        (!messages.is_empty()).then(|| v_flex().flex_none().children(messages).into_any_element());
    let body = match (&slot.phase, &slot.table) {
        (Phase::Connecting(_), _) => note(
            "result-note",
            vec![
                t!("result.waiting_connection").into(),
                crate::system::on_linux(t!("result.keychain"), t!("result.keychain_linux")).into(),
            ],
            cx,
        ),
        (Phase::Sent, _) => note("result-note", vec![t!("result.waiting").into()], cx),
        (Phase::Failed(_), _) => div().into_any_element(),
        (Phase::Run(_), Some(table)) => {
            let exportable = tab.read(cx).can_export(slot.id);
            grid(GridOf::Results(tab), table, menu, exportable, cx)
        }
        (Phase::Run(_), None) => {
            if slot
                .status
                .as_ref()
                .is_some_and(|status| status.state.is_final())
            {
                note("result-note", vec![t!("result.no_rows").into()], cx)
            } else {
                note("result-note", vec![t!("result.waiting").into()], cx)
            }
        }
    };
    let mut footer = Vec::new();
    let picked = slot
        .table
        .as_ref()
        .map_or(0, |table| table.read(cx).delegate().selected_rows().len());
    let block = slot
        .table
        .as_ref()
        .filter(|table| table.read(cx).delegate().block().is_some());
    if let Some(exporting) = tab
        .read(cx)
        .exporting()
        .filter(|exporting| exporting.slot == slot.id)
    {
        footer = export_footer(exporting, cx);
    } else if let Some(table) = block {
        let bar = block_bar(table.read(cx).delegate(), cx);
        return (message, body, Some(Footer::picked(bar)));
    } else if picked > 1 {
        let exportable = tab.read(cx).can_export(slot.id);
        let rows = slot.table.as_ref().map(|table| table.read(cx));
        let rows = rows.filter(|_| !tab.read(cx).is_running());
        let bar = selection_bar(rows, Some(exportable), picked, cx);
        return (message, body, Some(Footer::picked(bar)));
    } else if let Some((rows, time)) = slot.footer(cx) {
        let rows = slot
            .table
            .as_ref()
            .and_then(|table| filtered_rows(table.read(cx).delegate()))
            .unwrap_or(rows);
        footer.push(said("result-rows", rows));
        // Sorted, rows that come in may go above the rows in view, and filtered, the rows in view
        // may not reach the end: scrolling to the end is no sure way to load more.
        let arranged_more = slot.table.as_ref().is_some_and(|table| {
            let grid = table.read(cx).delegate();
            grid.arranged() && grid.more()
        });
        if arranged_more && let Some(table) = slot.table.clone() {
            footer.push(
                small_button("load-more", None, t!("sort.load_more").into(), cx)
                    .on_click(move |_, _, cx| table.read(cx).delegate().load_more_rows())
                    .into_any_element(),
            );
        }
        if let Some(time) = time {
            footer.push(div().child(time).into_any_element());
        }
        footer.push(div().flex_1().into_any_element());
        if let Some(cell) = slot
            .table
            .as_ref()
            .and_then(|table| selected_cell(table, cx))
        {
            footer.push(said("selected-cell", cell));
        }
        let can_export = tab.read(cx).can_export(slot.id);
        footer.push(export_button(can_export, tab.read(cx).exporting(), cx));
        if let Some(grid) = slot.table.as_ref().map(|table| table.read(cx).delegate()) {
            footer.extend(edit_footer(grid, cx));
        }
        let closed = slot
            .status
            .as_ref()
            .is_some_and(|status| matches!(status.state, RunState::Closed(_)));
        if closed && matches!(slot.closed_by, Some(result::ClosedBy::ResultSet(_))) {
            footer.push(
                div()
                    .max_w(px(320.))
                    .truncate()
                    .font_family(theme::code_font(cx))
                    .child(slot.source.head(tab.read(cx).kind()))
                    .into_any_element(),
            );
        }
        if slot.again_in_footer() {
            footer.push(run_again_button("footer-run-again", slot.id, cx).into_any_element());
        }
    }
    (message, body, Some(Footer::line(footer)))
}

/// The bar of a block of cells: how many, then Sum, Avg, Count, Min and Max of the numbers, or the
/// earliest and latest time, or the count alone; the values that are no numbers, and that only the
/// loaded rows count while more remain; Copy as `⌘C`, and × as `Esc`. A click on a figure copies
/// it.
pub(crate) fn block_bar(grid: &ResultGrid, cx: &Context<MainWindow>) -> Vec<AnyElement> {
    let tokens = tokens(cx);
    let Some(block) = grid.block() else {
        return Vec::new();
    };
    let (text, bold) =
        crate::safety::bold(&t!("selection.cells", cells = result::count(block.cells())));
    let text: SharedString = text.into();
    let highlights = bold.into_iter().map(|range| {
        (
            range,
            HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            },
        )
    });
    let mut parts = vec![
        div()
            .id("selection-cells")
            .flex_none()
            .test_support()
            .aria_label(text.clone())
            .child(StyledText::new(text).with_highlights(highlights))
            .into_any_element(),
    ];
    let dim = |id: &'static str, text: SharedString| {
        div()
            .id(id)
            .flex_none()
            .text_color(color(tokens.fg2))
            .test_support()
            .aria_label(text.clone())
            .child(text)
            .into_any_element()
    };
    let figure =
        |id: &'static str, label: Cow<'static, str>, shown: SharedString, copied: SharedString| {
            let label = SharedString::from(label);
            h_flex()
                .id(id)
                .flex_none()
                .gap(px(4.))
                .cursor_pointer()
                .test_support()
                .aria_label(SharedString::from(format!("{label} {shown}")))
                .child(div().text_color(color(tokens.fg2)).child(label))
                .child(div().child(shown))
                .on_click(cx.listener(move |this, _, _, cx| this.copy_figure(copied.clone(), cx)))
                .into_any_element()
        };
    let count = |count: usize| {
        figure(
            "figure-count",
            t!("selection.count"),
            result::count(count).into(),
            SharedString::from(count.to_string()),
        )
    };
    match grid.summary() {
        None => parts.push(dim(
            "selection-calculating",
            t!("selection.calculating").into(),
        )),
        Some(summary) => {
            if let Some(numbers) = &summary.numbers {
                let same = |text: &String| -> (SharedString, SharedString) {
                    (text.clone().into(), text.clone().into())
                };
                let (sum, sum_copied) = same(&numbers.sum);
                let (avg, avg_copied) = same(&numbers.avg);
                let (min, min_copied) = same(&numbers.min);
                let (max, max_copied) = same(&numbers.max);
                parts.push(figure("figure-sum", t!("selection.sum"), sum, sum_copied));
                parts.push(figure("figure-avg", t!("selection.avg"), avg, avg_copied));
                parts.push(count(summary.count));
                parts.push(figure("figure-min", t!("selection.min"), min, min_copied));
                parts.push(figure("figure-max", t!("selection.max"), max, max_copied));
            } else if let Some((earliest, latest)) = &summary.times {
                parts.push(count(summary.count));
                parts.push(figure(
                    "figure-earliest",
                    t!("selection.earliest"),
                    earliest.clone().into(),
                    earliest.clone().into(),
                ));
                parts.push(figure(
                    "figure-latest",
                    t!("selection.latest"),
                    latest.clone().into(),
                    latest.clone().into(),
                ));
            } else {
                parts.push(count(summary.count));
            }
            match summary.not_numbers {
                0 => {}
                1 => parts.push(dim(
                    "selection-not-numbers",
                    t!("selection.not_a_number").into(),
                )),
                n => parts.push(dim(
                    "selection-not-numbers",
                    t!("selection.not_numbers", count = result::count(n)).into(),
                )),
            }
        }
    }
    if !grid.whole() {
        parts.push(dim(
            "selection-loaded",
            t!("selection.of_loaded", rows = result::count(grid.loaded())).into(),
        ));
    }
    let clear: SharedString = t!("selection.clear").into();
    parts.extend([
        div().flex_1().into_any_element(),
        small_button(
            "selection-copy",
            Some(IconName::Copy),
            t!("selection.copy").into(),
            cx,
        )
        .on_click(cx.listener(|this, _, _, cx| this.copy(cx)))
        .into_any_element(),
        ui::tooltip::around(
            "selection-clear-tip",
            ui::button::icon_button("selection-clear", IconName::X, ICON, clear.clone())
                .ghost()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.clear_selection(window, cx);
                })),
            Tooltip::new("selection-clear-tooltip", clear).keys("escape"),
        )
        .into_any_element(),
    ]);
    parts
}

/// The rows picked, Copy as `⌘C`, Export Selection…, and × as `Esc`. `table`: of rows that can be
/// deleted now. `exportable`: whether Export Selection… is on; `None` without it.
pub(crate) fn selection_bar(
    table: Option<&gpui_kit::component::table::TableState<ResultGrid>>,
    exportable: Option<bool>,
    rows: usize,
    cx: &Context<MainWindow>,
) -> Vec<AnyElement> {
    let (text, bold) = crate::safety::bold(&t!("selection.rows", rows = result::count(rows)));
    let text: SharedString = text.into();
    let highlights = bold.into_iter().map(|range| {
        (
            range,
            HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            },
        )
    });
    let clear: SharedString = t!("selection.clear").into();
    let mut parts = vec![
        div()
            .id("selection-rows")
            .flex_none()
            .test_support()
            .aria_label(text.clone())
            .child(StyledText::new(text).with_highlights(highlights))
            .into_any_element(),
        div().flex_1().into_any_element(),
        small_button(
            "selection-copy",
            Some(IconName::Copy),
            t!("selection.copy").into(),
            cx,
        )
        .on_click(cx.listener(|this, _, _, cx| this.copy(cx)))
        .into_any_element(),
    ];
    parts.extend(exportable.map(|exportable| {
        ui::button::off(
            small_button(
                "selection-export",
                Some(IconName::FileUp),
                t!("selection.export").into(),
                cx,
            )
            .on_click(cx.listener(|this, _, window, cx| this.open_export_selection(window, cx))),
            !exportable,
        )
        .into_any_element()
    }));
    // An editable result deletes the rows picked, or restores them.
    if let Some(table) = table.filter(|table| table.delegate().edit.takes_rows().is_ok()) {
        let restores = ResultGrid::restores(table, false);
        let (id, icon, label) = if restores {
            (
                "selection-restore",
                IconName::Undo2,
                t!("edit.restore_rows"),
            )
        } else {
            ("selection-delete", IconName::Trash, t!("edit.delete_rows"))
        };
        parts.push(
            small_button(id, Some(icon), label.into(), cx)
                .on_click(cx.listener(|this, _, window, cx| this.delete_row(false, window, cx)))
                .into_any_element(),
        );
    }
    parts.extend([ui::tooltip::around(
        "selection-clear-tip",
        ui::button::icon_button("selection-clear", IconName::X, ICON, clear.clone())
            .ghost()
            .on_click(cx.listener(|this, _, window, cx| {
                this.clear_selection(window, cx);
            })),
        Tooltip::new("selection-clear-tooltip", clear).keys("escape"),
    )
    .into_any_element()]);
    parts
}

/// The rows of the line under a filtered grid: `34 of 1,200 loaded rows`, and `73 of 2,431 rows`
/// once every row is loaded.
fn filtered_rows(grid: &ResultGrid) -> Option<SharedString> {
    if grid.filter().is_empty() {
        return None;
    }
    let (shown, rows) = (result::count(grid.row_count()), result::count(grid.taken()));
    Some(if grid.whole() {
        t!("filter.of_rows", shown = shown, rows = rows).into()
    } else {
        t!("filter.of_loaded", shown = shown, rows = rows).into()
    })
}

/// Export… of the line under the grid. Each tab writes one file at a time: the export under way
/// elsewhere says why it is off.
pub(crate) fn export_button(
    can_export: bool,
    exporting: Option<&Exporting>,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let button = ui::button::off(
        small_button(
            "footer-export",
            Some(IconName::Download),
            t!("export.button").into(),
            cx,
        )
        .on_click(cx.listener(|this, _, window, cx| this.open_export(window, cx))),
        !can_export,
    );
    match exporting {
        Some(exporting) => ui::tooltip::around(
            "footer-export-tip",
            button,
            Tooltip::new(
                "footer-export-tooltip",
                t!("export.under_way", file = exporting.file()),
            ),
        )
        .into_any_element(),
        None => button.into_any_element(),
    }
}

/// The line under the grid while its rows go to a file: the rows and bytes written, and the share
/// of them from memory.
pub(crate) fn export_footer(exporting: &Exporting, cx: &Context<MainWindow>) -> Vec<AnyElement> {
    let written = exporting.written() as usize;
    let mut parts = Vec::new();
    if exporting.again {
        let text = exporting.status_text();
        parts.push(ui::spinner::spinner(cx).into_any_element());
        parts.push(
            div()
                .id("export-progress")
                .min_w_0()
                .truncate()
                .test_support()
                .aria_label(text.clone())
                .child(text)
                .into_any_element(),
        );
    } else {
        let total = exporting.total.max(1);
        let share = written.min(total) as f32 / total as f32;
        let text = exporting.share_text();
        parts.push(
            div()
                .min_w_0()
                .truncate()
                .child(t!("export.exporting", file = exporting.file()).to_string())
                .into_any_element(),
        );
        parts.push(ui::progress::bar(share, cx).into_any_element());
        parts.push(
            div()
                .id("export-progress")
                .flex_none()
                .test_support()
                .aria_label(text.clone())
                .child(text)
                .into_any_element(),
        );
    }
    parts.push(div().flex_1().into_any_element());
    parts.push(export_cancel("export-cancel", exporting.stopping, cx).into_any_element());
    parts
}

/// Cancel of an export's line, under the grid or in the status bar: the export stops, not what else
/// the tab runs.
pub(crate) fn export_cancel(
    id: &'static str,
    stopping: bool,
    cx: &Context<MainWindow>,
) -> impl IntoElement {
    ui::button::off(
        small_button(id, Some(IconName::Square), t!("toolbar.cancel").into(), cx)
            .on_click(cx.listener(|this, _, _, cx| this.cancel_export(cx))),
        stopping,
    )
}

/// A text of the line under the grid.
pub(crate) fn said(id: &'static str, text: SharedString) -> AnyElement {
    div()
        .id(id)
        .test_support()
        .aria_label(text.clone())
        .child(text)
        .into_any_element()
}

/// `Row 3 · amount`.
pub(crate) fn selected_cell(table: &Table, cx: &App) -> Option<SharedString> {
    let table = table.read(cx);
    let (row, col) = ResultGrid::selected_cell(table)?;
    let name = table.delegate().columns().get(col)?.name.clone();
    let number = table.delegate().number(row).text();
    Some(t!("result.cell", row = number, column = name).into())
}

/// Over the grid: what is not saved, and what came of the last save.
pub(crate) fn edit_lines(grid: &ResultGrid, cx: &Context<MainWindow>) -> Vec<AnyElement> {
    let mut lines = Vec::new();
    if grid.holds_edits() {
        lines.push(edit_bar(grid, cx));
    }
    let Some(notice) = &grid.edit.notice else {
        return lines;
    };
    let ways = notice.ways;
    let read_again = ways.read_again.map(|row| {
        let text = t!("documents.read_again_button").into();
        small_button("notice-read-again", None, text, cx)
            .on_click(cx.listener(move |this, _, _, cx| this.read_row_again(row, cx)))
    });
    let check = ways.check_again.then(|| {
        let text = t!("documents.check_again").into();
        small_button("notice-check-again", None, text, cx)
            .on_click(cx.listener(|this, _, _, cx| this.check_save(cx)))
    });
    let discard = ways.discard.then(|| {
        small_button("notice-discard", None, t!("edit.discard_edits").into(), cx)
            .on_click(cx.listener(|this, _, _, cx| this.discard_edits(cx)))
    });
    let icon = match notice.tone {
        Tone::Ok => MessageIcon::Done,
        Tone::Err => MessageIcon::Error,
        Tone::Warn => MessageIcon::Warn,
        Tone::Info => MessageIcon::Info,
    };
    lines.push(message_row(
        "edit-notice",
        notice.tone,
        icon,
        notice.text.clone(),
        None,
        read_again.into_iter().chain(check).chain(discard).collect(),
        cx,
    ));
    lines
}

/// Rows added, changed and to delete, Discard, Review & Save…, off over the rows one save deletes.
fn edit_bar(grid: &ResultGrid, cx: &Context<MainWindow>) -> AnyElement {
    let tokens = tokens(cx);
    let tally = grid.tally();
    let too_many = tally.too_many();
    let documents = grid.edit.target_document().is_some();
    let text: SharedString = if too_many {
        match documents {
            true => edit::documents::too_many_text(tally.deleted).into(),
            false => edit::too_many_text(tally.deleted).into(),
        }
    } else if documents {
        edit::documents::bar_text(tally).into()
    } else {
        edit::bar_text(tally).into()
    };
    h_flex()
        .id("edit-bar")
        .flex_none()
        .h(px(30.))
        .gap(px(8.))
        .pl(px(10.))
        .pr(px(8.))
        .bg(color(tokens.edit))
        .border_b_1()
        .border_color(color(tokens.line))
        .text_size(px(TEXT_SM))
        .text_color(color(tokens.fg))
        .whitespace_nowrap()
        .test_support()
        .aria_label(text.clone())
        .child(
            Icon::new(IconName::Pencil)
                .size(px(ICON_SM))
                .flex_none()
                .text_color(color(tokens.warn)),
        )
        .child(div().min_w_0().truncate().child(text))
        .child(div().flex_1())
        .child(
            small_button("discard-edits", None, t!("edit.discard").into(), cx)
                .on_click(cx.listener(|this, _, _, cx| this.discard_edits(cx))),
        )
        .child(ui::button::off(
            primary_button("review-edits", t!("edit.review").into(), "cmd-s", cx).on_click(
                cx.listener(|this, _, window, cx| {
                    this.review_edits(window, cx);
                }),
            ),
            too_many,
        ))
        .into_any_element()
}

/// The right end of the line under the grid: why a cell can't be edited, then the table and
/// `editable`, or `Read-only: …`.
pub(crate) fn edit_footer(grid: &ResultGrid, cx: &App) -> Vec<AnyElement> {
    let tokens = tokens(cx);
    let mut parts = Vec::new();
    if let Some(warning) = &grid.edit.warning {
        parts.push(
            div()
                .id("edit-warning")
                .min_w_0()
                .truncate()
                .text_color(color(tokens.warn))
                .test_support()
                .aria_label(warning.clone())
                .child(warning.clone())
                .into_any_element(),
        );
    }
    if let Some((editable, text)) = edit::footer(&grid.edit.state) {
        let stressed = grid.edit.stressed && !editable;
        parts.push(
            h_flex()
                .id("edit-state")
                .flex_none()
                .gap(px(5.))
                .when(editable || stressed, |this| {
                    this.text_color(color(tokens.fg))
                })
                .when(stressed, |this| this.font_weight(FontWeight::SEMIBOLD))
                .test_support()
                .aria_label(text.clone())
                .when(stressed, |this| this.aria_description("stressed"))
                .child(
                    Icon::new(if editable {
                        IconName::Pencil
                    } else {
                        IconName::Lock
                    })
                    .size(px(ICON_SM))
                    .flex_none(),
                )
                .child(text)
                .into_any_element(),
        );
    }
    parts
}

/// Where the menu of the grid opened, and the column it is of.
pub(crate) type GridMenu<'a> = (Point<Pixels>, Option<usize>, &'a Entity<MenuState>);

pub(crate) type Table = Entity<gpui_kit::component::table::TableState<ResultGrid>>;

/// What the rows of a grid are, which decides the menu of its cells.
#[derive(Clone, Copy)]
pub(crate) enum GridOf<'a> {
    Results(&'a Entity<QueryTab>),
    /// The points of a collection, which only read.
    Points,
    /// The documents of a collection.
    Documents(&'a Entity<DocumentsView>),
}

const HEADER: Pixels = px(36.);
const PINNED_EDGE: Pixels = px(2.);

/// `exportable`: Export… of the cell's menu is on, where the menu has it.
pub(crate) fn grid(
    of: GridOf,
    table: &Table,
    menu: Option<GridMenu>,
    exportable: bool,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let running = match of {
        GridOf::Results(tab) => tab.read(cx).is_running(),
        GridOf::Points => false,
        GridOf::Documents(view) => !view.read(cx).takes_edits(),
    };
    let can_undo = !running && table.read(cx).delegate().edit.can_undo();
    // Bound only while they do something, so the Edit menu greys them out.
    let takes_rows = !running && table.read(cx).delegate().edit.takes_rows().is_ok();
    let row = px(theme::grid_row(cx));
    let pinned = ResultGrid::pinned_part(table.read(cx), HEADER, row);
    let dragging = table.read(cx).delegate().dragging();
    div()
        .id("result-grid")
        .relative()
        .size_full()
        .key_context(GRID_CONTEXT)
        .test_support()
        .on_action(cx.listener(move |this, _: &CopyCells, _, cx| {
            this.copy(cx);
        }))
        // The menu bar's Edit menu: Copy copies the cells, Undo takes back the last cell edited,
        // Select All picks every row; Cut and Paste stay greyed out.
        .on_action(cx.listener(|this, _: &input::Copy, _, cx| this.copy(cx)))
        .when(can_undo, |this| {
            this.on_action(cx.listener(|this, _: &input::Undo, _, cx| this.undo_edit(cx)))
        })
        .on_action(
            cx.listener(|this, _: &input::SelectAll, window, cx| this.select_all_rows(window, cx)),
        )
        .on_action(cx.listener(|this, _: &EditCell, window, cx| this.edit_cell(false, window, cx)))
        .on_action(
            cx.listener(|this, _: &FollowForeignKey, window, cx| this.follow_cell_key(window, cx)),
        )
        .on_action(cx.listener(|this, _: &SetNull, _, cx| this.set_null(false, cx)))
        .on_action(
            cx.listener(|this, _: &SelectAllRows, window, cx| this.select_all_rows(window, cx)),
        )
        .on_action(cx.listener(|this, _: &ClearSelection, window, cx| {
            if !this.clear_selection(window, cx) {
                cx.propagate();
            }
        }))
        .on_action(cx.listener(|this, _: &ExtendUp, _, cx| this.extend_selection(Edge::Up, cx)))
        .on_action(cx.listener(|this, _: &ExtendDown, _, cx| this.extend_selection(Edge::Down, cx)))
        .on_action(cx.listener(|this, _: &ExtendLeft, _, cx| this.extend_selection(Edge::Left, cx)))
        .on_action(
            cx.listener(|this, _: &ExtendRight, _, cx| this.extend_selection(Edge::Right, cx)),
        )
        .on_action(cx.listener(|this, _: &UndoEdit, _, cx| this.undo_edit(cx)))
        .when(takes_rows, |this| {
            this.on_action(
                cx.listener(|this, _: &AddRow, window, cx| this.add_row(false, window, cx)),
            )
            .on_action(cx.listener(|this, _: &DuplicateRow, window, cx| {
                this.duplicate_row(false, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &DeleteRow, window, cx| this.delete_row(false, window, cx)),
            )
        })
        // Find in the grid finds in its results; the editor's bar does not hear these keys.
        .on_action(cx.listener(|this, _: &Find, window, cx| {
            this.find_in_results(true, |find, window, cx| find.show(window, cx), window, cx)
        }))
        .on_action(cx.listener(|this, _: &FindNext, window, cx| {
            this.find_in_results(false, |find, _, cx| find.step(true, cx), window, cx)
        }))
        .on_action(cx.listener(|this, _: &FindPrevious, window, cx| {
            this.find_in_results(false, |find, _, cx| find.step(false, cx), window, cx)
        }))
        .on_action(|_: &ShowReplace, _, _| {})
        .on_action(|_: &ReplaceAll, _, _| {})
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if this.grid_space(event, window, cx) {
                cx.stop_propagation();
            }
        }))
        // `Cmd+S` in the grid reviews the edits while there are some, else saves the file.
        .on_action(cx.listener(|this, _: &SaveFile, window, cx| {
            if !this.review_edits(window, cx) {
                cx.propagate();
            }
        }))
        .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
            if event.button == MouseButton::Right {
                this.open_grid_menu(event.position, window, cx);
            }
        }))
        .child(
            // The selected cell shows where the keys go; the framework's ring is rounded.
            DataTable::new(table)
                .with_size(Size::Size(row))
                .header_row_height(HEADER)
                .stripe(false)
                .bordered(false)
                .focus_ring(false)
                .fixed_cols_border(pinned.is_none()),
        )
        // One line over the header and the rows: in the cells, the borders of the rows and the
        // handle that drags the header's width would cut it.
        .when_some(pinned, |this, pinned| {
            this.child(
                div()
                    .id("pinned-edge")
                    .test_support()
                    .absolute()
                    .top_0()
                    .left(pinned.width - PINNED_EDGE)
                    .w(PINNED_EDGE)
                    .h(pinned.height)
                    .max_h_full()
                    .bg(color(tokens(cx).edge)),
            )
        })
        .when(dragging, |this| this.child(drag_edges(table)))
        .when_some(menu, |this, (position, column, state)| match column {
            Some(col) => {
                this.child(column_menu(position, col, state, table, cx).into_any_element())
            }
            None => {
                this.child(grid_menu(position, state, of, table, exportable, cx).into_any_element())
            }
        })
        .into_any_element()
}

/// While a drag picks cells: past an edge of the grid the block follows that way, and the button
/// let go anywhere ends the drag. It takes no clicks from the grid.
fn drag_edges(table: &Table) -> impl IntoElement + use<> {
    let table = table.downgrade();
    canvas(
        |_, _, _| {},
        move |area, _, window, _| {
            let moved = table.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let held = event.pressed_button == Some(MouseButton::Left);
                let at = event.position;
                let edge = if at.y < area.top() + HEADER {
                    Some(Edge::Up)
                } else if at.y > area.bottom() {
                    Some(Edge::Down)
                } else if at.x < area.left() {
                    Some(Edge::Left)
                } else if at.x > area.right() {
                    Some(Edge::Right)
                } else {
                    None
                };
                let _ = moved.update(cx, |table, cx| {
                    if held {
                        ResultGrid::drag_edge(table, edge, cx);
                    } else {
                        table.delegate_mut().drag_ended();
                        cx.notify();
                    }
                });
            });
            let up = table.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                    let _ = up.update(cx, |table, cx| {
                        table.delegate_mut().drag_ended();
                        cx.notify();
                    });
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// The rows of the cell's menu, for the keys.
pub const GRID_MENU_ITEMS: usize = 9;
/// Of a cell of a collection: Find Similar Points, Copy and Copy with Headers.
pub const POINT_MENU_ITEMS: usize = 3;
/// Of a cell of a document: those of [`edit_items`] and [`row_items`], Copy, Copy with Headers, Copy
/// for the database's shell, Export… and Follow Link.
pub const DOCUMENT_MENU_ITEMS: usize = 12;

/// The rows of the menu of column `col`.
pub fn column_menu_items(grid: &ResultGrid, col: usize) -> usize {
    match &grid.served {
        None => 9,
        Some(served) => {
            let linked = served.links.iter().any(|linked| linked.col == col);
            8 + usize::from(served.added.contains(&col)) + usize::from(linked)
        }
    }
}

/// A column's menu: Sort Ascending, Sort Descending, Clear Sort; Filter…, Clear Filter; Pin Column
/// or Unpin Column; Select Column, Copy Column and Copy Name; where a key of documents points;
/// Remove Column of one the user added.
/// Points sort by a number or date key with an index only.
fn column_menu(
    position: Point<Pixels>,
    col: usize,
    state: &Entity<MenuState>,
    table: &Table,
    cx: &Context<MainWindow>,
) -> impl IntoElement + use<> {
    let table = table.read(cx);
    let grid = table.delegate();
    let direction = grid
        .sort()
        .iter()
        .find(|sort| sort.col == col)
        .map(|sort| sort.direction);
    let filtered = grid.condition(col).is_some();
    let served = grid.served.as_ref();
    let sort = move |direction: Option<Direction>| {
        ui::listen(cx, move |this: &mut MainWindow, window, cx| {
            this.sort_column(col, direction, window, cx);
            this.focus_grid(window, cx);
        })
    };
    let mut menu = Menu::new(
        "column-menu",
        state,
        220.,
        ui::listen(cx, |this: &mut MainWindow, window, cx| {
            this.close_grid_menu(window, cx)
        }),
    );
    let why = |off: &[(usize, SharedString)]| {
        let found = off.iter().find(|(at, _)| *at == col);
        found.map(|(_, why)| why.clone())
    };
    let unsortable = served.and_then(|served| why(&served.unsortable));
    let sort_item = |item: MenuItem, direction: Direction| match &unsortable {
        Some(why) => item.disabled(true).detail(why.clone()),
        None => item.on_choose(sort(Some(direction))),
    };
    menu = menu
        .item(sort_item(
            MenuItem::new("menu-sort-ascending", t!("sort.ascending"))
                .icon(IconName::ArrowUp)
                .checked(direction == Some(Direction::Ascending)),
            Direction::Ascending,
        ))
        .item(sort_item(
            MenuItem::new("menu-sort-descending", t!("sort.descending"))
                .icon(IconName::ArrowDown)
                .checked(direction == Some(Direction::Descending)),
            Direction::Descending,
        ))
        .item(
            MenuItem::new("menu-clear-sort", t!("sort.clear"))
                .disabled(direction.is_none())
                .on_choose(sort(None)),
        );
    let unfilterable = match grid.score_col() == Some(col) {
        true => Some(t!("similar.not_a_key").into()),
        false => served.and_then(|served| why(&served.unfilterable)),
    };
    let item = MenuItem::new("menu-filter", t!("filter.filter"))
        .icon(IconName::Funnel)
        .rule_before(true);
    menu = menu.item(match unfilterable {
        Some(why) => item.disabled(true).detail(why),
        None => item.on_choose(ui::listen(cx, move |this: &mut MainWindow, window, cx| {
            this.filter_column(col, window, cx)
        })),
    });
    // Data has no filter of its own to clear: the WHERE field holds it.
    if served.is_none() {
        menu = menu.item(
            MenuItem::new("menu-clear-filter", t!("filter.clear_filter"))
                .icon(IconName::FunnelX)
                .disabled(!filtered)
                .on_choose(ui::listen(cx, move |this: &mut MainWindow, window, cx| {
                    this.unfilter_column(col, cx);
                    this.focus_grid(window, cx);
                })),
        );
    }
    let pinned = grid.pins().has(col);
    let pin = if pinned {
        MenuItem::new("menu-pin-column", t!("pin.unpin")).icon(IconName::PinOff)
    } else {
        MenuItem::new("menu-pin-column", t!("pin.pin")).icon(IconName::Pin)
    };
    let fits = pinned || ResultGrid::pin_fits(table, col, cx);
    let pin = if fits {
        pin.on_choose(ui::listen(cx, move |this: &mut MainWindow, window, cx| {
            this.pin_column(col, !pinned, window, cx);
        }))
    } else {
        pin.disabled(true).detail(t!("pin.no_room"))
    };
    let menu = menu
        .item(pin.rule_before(true))
        .item(
            MenuItem::new("menu-select-column", t!("sort.select_column"))
                .rule_before(true)
                .on_choose(ui::listen(cx, move |this: &mut MainWindow, window, cx| {
                    this.select_column(col, window, cx)
                })),
        )
        .item(
            MenuItem::new("menu-copy-column", t!("sort.copy_column"))
                .icon(IconName::Copy)
                .on_choose(ui::listen(cx, move |this: &mut MainWindow, _, cx| {
                    this.copy_column(col, cx)
                })),
        )
        .item(
            MenuItem::new("menu-copy-name", t!("sort.copy_name"))
                .on_choose(ui::listen(cx, move |this: &mut MainWindow, _, cx| {
                    this.copy_column_name(col, cx)
                })),
        );
    let linked = grid.linked(col);
    let menu = menu.items(linked.map(|linked| links_item(state, linked, cx)));
    let added = served.is_some_and(|served| served.added.contains(&col));
    let remove = added.then(|| {
        MenuItem::new("menu-remove-column", t!("documents.remove_column"))
            .rule_before(true)
            .on_choose(ui::listen(cx, move |this: &mut MainWindow, window, cx| {
                this.remove_column(col, window, cx)
            }))
    });
    ui::menu::at(position, menu.items(remove))
}

/// The strip over a sorted or filtered grid: a chip for each column of the order, then one for each
/// filter, each with ×, then Clear All; on the right, that a sort or a filter runs, the edited rows
/// a filter keeps in view, and that only the loaded rows count while more remain.
fn strip(table: &Table, cx: &Context<MainWindow>) -> Option<AnyElement> {
    let tokens = tokens(cx);
    let grid = table.read(cx).delegate();
    if !grid.arranged() {
        return None;
    }
    let mut strip = h_flex()
        .id("sort-strip")
        .test_support()
        .flex_none()
        .h(px(STRIP))
        .px(px(10.))
        .gap(px(6.))
        .bg(color(tokens.panel))
        .border_b_1()
        .border_color(color(tokens.line))
        .text_size(px(TEXT_SM))
        .text_color(color(tokens.fg2))
        .whitespace_nowrap();
    let chip = |id: ElementId, icon: IconName, label: SharedString, text: SharedString| {
        h_flex()
            .id(id)
            .test_support()
            .aria_label(label)
            .flex_none()
            .h(px(HIT))
            .pl(px(8.))
            .pr(px(4.))
            .gap(px(4.))
            .bg(color(tokens.bg))
            .border_1()
            .border_color(color(tokens.edge))
            .text_color(color(tokens.fg))
            .font_family(theme::code_font(cx))
            .child(
                Icon::new(icon)
                    .size(px(ICON_SM))
                    .flex_none()
                    .text_color(color(tokens.fg2)),
            )
            .child(text)
    };
    let remove = |id: ElementId, tip: ElementId, tooltip: ElementId, label: SharedString| {
        (
            ui::button::icon_button(id, IconName::X, ICON_SM, label.clone())
                .ghost()
                .size(px(18.)),
            tip,
            Tooltip::new(tooltip, label),
        )
    };
    for sort in grid.sort() {
        let col = sort.col;
        let name: SharedString = grid.column_name(col).to_owned().into();
        let (icon, label): (_, SharedString) = match sort.direction {
            Direction::Ascending => (
                IconName::ArrowUp,
                t!("sort.chip_ascending", column = name).into(),
            ),
            Direction::Descending => (
                IconName::ArrowDown,
                t!("sort.chip_descending", column = name).into(),
            ),
        };
        let (button, tip, tooltip) = remove(
            ("sort-chip-remove", col).into(),
            ("sort-chip-remove-tip", col).into(),
            ("sort-chip-remove-tooltip", col).into(),
            t!("sort.remove", column = name).into(),
        );
        strip = strip.child(chip(("sort-chip", col).into(), icon, label, name).child(
            ui::tooltip::around(
                tip,
                button.on_click({
                    let table = table.clone();
                    move |_, _, cx| {
                        table.update(cx, |table, cx| ResultGrid::unsort_column(table, col, cx))
                    }
                }),
                tooltip,
            ),
        ));
    }
    for condition in grid.filter() {
        let col = condition.col;
        let name = grid.column_name(col);
        let text: SharedString = condition.chip(name).into();
        let (button, tip, tooltip) = remove(
            ("filter-chip-remove", col).into(),
            ("filter-chip-remove-tip", col).into(),
            ("filter-chip-remove-tooltip", col).into(),
            t!("filter.remove", column = name).into(),
        );
        let filter_box = grid.chip_filter_box(col);
        strip = strip.child(
            div().relative().flex_none().child(
                chip(
                    ("filter-chip", col).into(),
                    IconName::Funnel,
                    text.clone(),
                    text,
                )
                .cursor_pointer()
                .when(filter_box.is_some(), |chip| {
                    chip.border_color(color(tokens.accent))
                })
                .on_mouse_down(MouseButton::Left, {
                    let table = table.clone();
                    move |event, _, cx| {
                        table.update(cx, |table, _| {
                            table.delegate_mut().press_chip(col, event.position)
                        })
                    }
                })
                .on_click({
                    let table = table.clone();
                    move |event, window, cx| {
                        table.update(cx, |table, cx| {
                            ResultGrid::click_chip(table, col, event, window, cx)
                        })
                    }
                })
                .child(ui::tooltip::around(
                    tip,
                    button.on_click({
                        let table = table.clone();
                        move |_, window, cx| {
                            cx.stop_propagation();
                            table.update(cx, |table, cx| {
                                ResultGrid::unfilter_column(table, col, cx);
                                window.focus(&table.focus_handle(cx), cx);
                            })
                        }
                    }),
                    tooltip,
                ))
                .when_some(filter_box, |chip, filter_box| {
                    chip.child(crate::filter_box::under(filter_box))
                }),
            ),
        );
    }
    strip = strip.child(
        ui::button::small("sort-clear", t!("sort.clear_all"))
            .ghost()
            .on_click({
                let table = table.clone();
                move |_, _, cx| table.update(cx, ResultGrid::clear_all)
            }),
    );
    let kept = grid.kept_rows();
    if kept > 0 {
        let text: SharedString = if kept == 1 {
            t!("filter.kept_one").into()
        } else {
            t!("filter.kept", rows = result::count(kept)).into()
        };
        strip = strip.child(
            div()
                .id("filter-kept")
                .flex_none()
                .test_support()
                .aria_label(text.clone())
                .child(text),
        );
    }
    strip = strip.child(div().flex_1());
    let running = if grid.is_filtering() {
        Some(t!("filter.filtering"))
    } else if grid.is_sorting() {
        Some(t!("sort.sorting"))
    } else {
        None
    };
    if let Some(text) = running {
        let text: SharedString = text.into();
        strip = strip.child(
            ui::spinner::waiting(text.clone(), cx)
                .id("sort-sorting")
                .flex_none()
                .test_support()
                .aria_label(text),
        );
    } else {
        if !grid.whole() {
            let text: SharedString = t!(
                "find.loaded_rows",
                rows = crate::tree::count_text(grid.taken())
            )
            .into();
            strip = strip.child(
                div()
                    .id("sort-loaded")
                    .flex_none()
                    .test_support()
                    .aria_label(text.clone())
                    .child(text),
            );
        }
    }
    Some(strip.into_any_element())
}

/// The cell's menu: Edit Cell, Set to NULL, Revert Cell, then Copy and Copy with Headers.
fn grid_menu(
    position: Point<Pixels>,
    state: &Entity<MenuState>,
    of: GridOf,
    table: &Table,
    exportable: bool,
    cx: &Context<MainWindow>,
) -> impl IntoElement + use<> {
    let export = MenuItem::new("menu-export", t!("export.button"))
        .icon(IconName::Download)
        .keys(crate::shortcuts::label("cmd-shift-e"))
        .disabled(!exportable)
        .rule_before(true)
        .on_choose(ui::listen(cx, |this: &mut MainWindow, window, cx| {
            this.open_export(window, cx)
        }));
    let copy = |rule: bool| {
        [
            MenuItem::new("menu-copy", t!("result.copy"))
                .icon(IconName::Copy)
                .keys(crate::shortcuts::label("cmd-c"))
                .rule_before(rule)
                .on_choose(ui::listen(cx, |this: &mut MainWindow, _, cx| {
                    this.copy_from_menu(false, cx)
                })),
            MenuItem::new("menu-copy-headers", t!("result.copy_headers"))
                .on_choose(ui::listen(cx, |this: &mut MainWindow, _, cx| {
                    this.copy_from_menu(true, cx)
                })),
        ]
    };
    let close = ui::listen(cx, |this: &mut MainWindow, window, cx| {
        this.close_grid_menu(window, cx)
    });
    let tab = match of {
        GridOf::Results(tab) => tab,
        GridOf::Points => {
            let menu = Menu::new("grid-menu", state, 220., close)
                .item(similar_item(table, cx))
                .items(copy(true))
                .item(export);
            return ui::menu::at(position, menu);
        }
        GridOf::Documents(view) => {
            let menu = Menu::new("grid-menu", state, 260., close)
                .items(edit_items(view, table, cx))
                .items(row_items(table, view.read(cx).takes_edits(), cx))
                .items(copy(true))
                .item(notation_item(view, cx))
                .item(export)
                .item(follow_item(view, table, cx))
                // Items that say why they are off make it higher than twelve rows.
                .full();
            return ui::menu::at(position, menu);
        }
    };
    let running = tab.read(cx).is_running();
    let shown = tab
        .read(cx)
        .results()
        .shown_slot()
        .and_then(|slot| slot.table.as_ref())
        .map(|table| table.read(cx));
    let (editable, edited) = shown
        .and_then(|table| {
            let (row, col) = ResultGrid::target_cell(table, true)?;
            let grid = table.delegate();
            Some((
                grid.edit.check_cell(row, col, grid.columns()).is_ok(),
                grid.edit.edited(row, col).is_some(),
            ))
        })
        .unwrap_or((false, false));
    let keys = key_items(state, tab, cx);
    // Show Referencing Rows and the reason a key leads nowhere fit on their lines.
    let width = if keys.is_empty() { 220. } else { 260. };
    let menu = Menu::new("grid-menu", state, width, close)
        .item(
            MenuItem::new("menu-edit-cell", t!("edit.edit_cell"))
                .icon(IconName::Pencil)
                .keys(crate::shortcuts::label("enter"))
                .disabled(!editable)
                .on_choose(ui::listen(cx, |this: &mut MainWindow, window, cx| {
                    this.edit_cell(true, window, cx)
                })),
        )
        .item(
            MenuItem::new("menu-set-null", t!("edit.set_null"))
                .keys(crate::shortcuts::label("cmd-shift-n"))
                .disabled(!editable)
                .on_choose(ui::listen(cx, |this: &mut MainWindow, window, cx| {
                    this.set_null(true, cx);
                    this.focus_grid(window, cx);
                })),
        )
        .item(
            MenuItem::new("menu-revert", t!("edit.revert"))
                .icon(IconName::Undo2)
                .disabled(!edited)
                .on_choose(ui::listen(cx, |this: &mut MainWindow, window, cx| {
                    this.revert_cell(cx);
                    this.focus_grid(window, cx);
                })),
        )
        .items(row_items(table, !running, cx))
        .items(copy(true))
        .item(export)
        .items(keys);
    ui::menu::at(position, menu)
}

/// Add Row, Duplicate Row, and Delete Row or Restore Row, off where Edit Cell is off for every cell.
/// `takes`: nothing under way keeps the rows as they are.
fn row_items(table: &Table, takes: bool, cx: &Context<MainWindow>) -> [MenuItem; 3] {
    let table = table.read(cx);
    let rows = takes && table.delegate().edit.takes_rows().is_ok();
    let restores = ResultGrid::restores(table, true);
    let only_unread = ResultGrid::only_unread(table, true);
    [
        MenuItem::new("menu-add-row", t!("edit.add_row"))
            .icon(IconName::ListPlus)
            .keys(crate::shortcuts::label("alt-cmd-i"))
            .disabled(!rows)
            .on_choose(ui::listen(cx, |this: &mut MainWindow, window, cx| {
                this.close_grid_menu(window, cx);
                this.add_row(true, window, cx);
            })),
        MenuItem::new("menu-duplicate-row", t!("edit.duplicate_row"))
            .icon(IconName::CopyPlus)
            .keys(crate::shortcuts::label("cmd-d"))
            .disabled(!rows)
            .on_choose(ui::listen(cx, |this: &mut MainWindow, window, cx| {
                this.duplicate_row(true, window, cx);
                this.focus_grid(window, cx);
            })),
        MenuItem::new(
            "menu-delete-row",
            match restores {
                true => t!("edit.restore_row"),
                false => t!("edit.delete_row"),
            },
        )
        .icon(match restores {
            true => IconName::Undo2,
            false => IconName::Trash,
        })
        .keys(crate::shortcuts::label("cmd-backspace"))
        .disabled(!rows || only_unread)
        .on_choose(ui::listen(cx, |this: &mut MainWindow, window, cx| {
            this.delete_row(true, window, cx);
        })),
    ]
}

/// What a cell of a document can be made into. Removing its key is another thing than NULL in it.
fn edit_items(
    view: &Entity<DocumentsView>,
    table: &Table,
    cx: &Context<MainWindow>,
) -> [MenuItem; 4] {
    let cell = ResultGrid::target_cell(table.read(cx), true);
    let cell = cell.filter(|_| view.read(cx).takes_edits());
    let grid = table.read(cx).delegate();
    let editable = cell.is_some_and(|(row, col)| grid.may_edit(row, col).is_ok());
    let missing =
        cell.is_some_and(|(row, col)| grid.is_missing(row, col) || grid.is_made_id_at(row, col));
    let edited = cell.is_some_and(|(row, col)| grid.edit.is_edited(row, col));
    [
        MenuItem::new("menu-edit-cell", t!("edit.edit_cell"))
            .icon(IconName::Pencil)
            .keys(crate::shortcuts::label("enter"))
            .disabled(!editable)
            .on_choose(ui::listen(cx, |this: &mut MainWindow, window, cx| {
                this.edit_cell(true, window, cx)
            })),
        MenuItem::new("menu-set-null", t!("edit.set_null"))
            .keys(crate::shortcuts::label("cmd-shift-n"))
            .disabled(!editable)
            .on_choose(ui::listen(cx, |this: &mut MainWindow, window, cx| {
                this.set_null(true, cx);
                this.focus_grid(window, cx);
            })),
        MenuItem::new("menu-remove-key", t!("documents.remove_key"))
            .disabled(!editable || missing)
            .on_choose(ui::listen(cx, |this: &mut MainWindow, window, cx| {
                this.remove_key(cx);
                this.focus_grid(window, cx);
            })),
        MenuItem::new("menu-revert", t!("edit.revert"))
            .icon(IconName::Undo2)
            .disabled(!edited)
            .on_choose(ui::listen(cx, |this: &mut MainWindow, window, cx| {
                this.revert_cell(cx);
                this.focus_grid(window, cx);
            })),
    ]
}

/// Copy of what Copy takes as the shell of the database reads it.
fn notation_item(view: &Entity<DocumentsView>, cx: &Context<MainWindow>) -> MenuItem {
    let view = view.read(cx);
    let label = t!("result.copy_for", shell = view.notation());
    let item = MenuItem::new("menu-copy-notation", label);
    match view.nothing_typed(cx) {
        Some(why) => item.disabled(true).detail(why),
        None => item.on_choose(ui::listen(cx, |this: &mut MainWindow, _, cx| {
            this.copy_notation(cx)
        })),
    }
}

/// Follow Link of a cell of a document, or Follow Link… while no one said where its key points.
fn follow_item(view: &Entity<DocumentsView>, table: &Table, cx: &Context<MainWindow>) -> MenuItem {
    let cell = ResultGrid::target_cell(table.read(cx), true);
    let lead = cell.map(|(row, col)| (row, col, view.read(cx).lead(row, col, cx)));
    let known = cell.and_then(|(_, col)| table.read(cx).delegate().linked(col));
    let label = match known.is_some_and(|linked| !linked.gone) {
        true => t!("link.follow"),
        false => t!("link.choose"),
    };
    let item = MenuItem::new("menu-follow-link", label)
        .icon(IconName::ArrowRight)
        .keys(crate::shortcuts::label("cmd-down"))
        .rule_before(true);
    match lead {
        Some((row, col, Ok(_))) => {
            let item = match known.filter(|linked| linked.gone) {
                Some(linked) => item.detail(t!("link.gone", collection = linked.to)),
                None => item,
            };
            item.on_choose(ui::listen(cx, move |this: &mut MainWindow, window, cx| {
                this.follow_id_at(row, col, window, cx)
            }))
        }
        Some((_, _, Err(why))) => item.disabled(true).detail(why),
        None => item.disabled(true),
    }
}

/// Links to customers ▸ of the menu of a head: Change… and Remove Link beside it.
fn links_item(state: &Entity<MenuState>, linked: &LinkedCol, cx: &Context<MainWindow>) -> MenuItem {
    let col = linked.col;
    let sub = state.read(cx).sub().cloned().map(|sub| {
        let parent = state.clone();
        Menu::new("links-menu", &sub, 180., move |window, cx| {
            ui::menu::close_sub(&parent, window, cx)
        })
        .nested()
        .item(
            MenuItem::new("menu-change-link", t!("link.change")).on_choose(ui::listen(
                cx,
                move |this: &mut MainWindow, window, cx| {
                    this.close_grid_menu(window, cx);
                    this.change_link(col, window, cx);
                },
            )),
        )
        .item(
            MenuItem::new("menu-remove-link", t!("link.remove")).on_choose(ui::listen(
                cx,
                move |this: &mut MainWindow, window, cx| {
                    this.close_grid_menu(window, cx);
                    this.remove_link(col, window, cx);
                },
            )),
        )
    });
    let parent = state.clone();
    MenuItem::new("menu-links", t!("link.links_to", collection = linked.to))
        .icon(IconName::ArrowRight)
        .rule_before(true)
        .opens(sub)
        .on_choose(move |window, cx| ui::menu::open_sub(&parent, 2, window, cx))
}

/// Find Similar Points of a row of a collection.
fn similar_item(table: &Table, cx: &Context<MainWindow>) -> MenuItem {
    let item = MenuItem::new("menu-find-similar", t!("similar.find"));
    let table = table.read(cx);
    let grid = table.delegate();
    let point =
        ResultGrid::target_cell(table, true).and_then(|(row, _)| grid.point(grid.shown_row(row)?));
    let off = grid.served.as_ref();
    match (off.and_then(|served| served.no_similar.clone()), point) {
        (Some(why), _) => item.disabled(true).detail(why),
        (None, None) => item.disabled(true).detail(t!("similar.no_id")),
        (None, Some(point)) => item
            .on_choose(ui::listen(cx, move |this: &mut MainWindow, window, cx| {
                this.find_similar(point.clone(), window, cx)
            })),
    }
}

/// Follow Foreign Key and Show Referencing Rows, in the menu of a cell of rows that come from a
/// table. Show Referencing Rows opens the tables that point at the row beside it.
fn key_items(
    state: &Entity<MenuState>,
    tab: &Entity<QueryTab>,
    cx: &Context<MainWindow>,
) -> Vec<MenuItem> {
    let Some(table) = tab
        .read(cx)
        .results()
        .shown_slot()
        .and_then(|slot| slot.table.clone())
    else {
        return Vec::new();
    };
    let table = table.read(cx);
    let grid = table.delegate();
    let (follow, back): (Result<(), SharedString>, Result<Vec<Way>, SharedString>) =
        match (&grid.links, ResultGrid::target_cell(table, true)) {
            (Links::Unknown, _) => return Vec::new(),
            (_, None) => return Vec::new(),
            (Links::Reading, _) => {
                let text: SharedString = t!("follow.reading").into();
                (Err(text.clone()), Err(text))
            }
            (Links::Failed(reason), _) => (Err(reason.clone()), Err(reason.clone())),
            (Links::Ready(_), Some((row, _))) if grid.unknown_row(row) => {
                let text: SharedString = if grid.edit.is_new(row) {
                    t!("follow.new_row").into()
                } else {
                    t!("follow.unread_row").into()
                };
                (Err(text.clone()), Err(text))
            }
            (Links::Ready(links), Some((row, col))) => {
                let follow = match grid.ways(row, col) {
                    Ways::Keys(_) => Ok(()),
                    Ways::None => Err(SharedString::default()),
                    Ways::Edited => Err(t!("follow.edited").into()),
                    Ways::Null => Err(t!("follow.is_null").into()),
                };
                let back = match (&links.back_failed, links.back.is_empty()) {
                    (Some(reason), _) => Err(reason.clone()),
                    (None, true) => Err(t!("follow.no_referencing").into()),
                    (None, false) => {
                        let ways = grid.back_ways(row);
                        if ways.is_empty() {
                            Err(t!("follow.referencing_null").into())
                        } else {
                            Ok(ways)
                        }
                    }
                };
                (follow, back)
            }
        };
    let cell = ResultGrid::target_cell(table, true);
    let mut follow_item = MenuItem::new("menu-follow-key", t!("follow.heading"))
        .icon(IconName::ArrowRight)
        .keys(crate::shortcuts::label("cmd-down"))
        .rule_before(true);
    follow_item = match follow {
        Ok(()) => {
            follow_item.on_choose(ui::listen(cx, move |this: &mut MainWindow, window, cx| {
                if let Some((row, col)) = cell {
                    this.follow_key_at(row, col, window, cx);
                }
            }))
        }
        Err(why) if why.is_empty() => follow_item.disabled(true),
        Err(why) => follow_item.disabled(true).detail(why),
    };
    let mut back_item =
        MenuItem::new("menu-referencing", t!("follow.referencing")).icon(IconName::CornerDownRight);
    back_item = match back {
        Ok(ways) => {
            let sub = state.read(cx).sub().cloned().map(|sub| {
                let parent = state.clone();
                let items = ways.iter().enumerate().map(|(ix, way)| {
                    let way = way.clone();
                    let tab = tab.clone();
                    MenuItem::new(("menu-referencing-item", ix), way.link.relation.clone())
                        .icon(IconName::Table2)
                        .detail(way.condition.clone())
                        .on_choose(ui::listen(cx, move |this: &mut MainWindow, window, cx| {
                            this.close_grid_menu(window, cx);
                            this.follow_way(&tab, way.clone(), window, cx);
                        }))
                });
                Menu::new("referencing-menu", &sub, 250., move |window, cx| {
                    ui::menu::close_sub(&parent, window, cx)
                })
                .nested()
                .items(items)
            });
            let parent = state.clone();
            let count = ways.len();
            back_item
                .opens(sub)
                .on_choose(move |window, cx| ui::menu::open_sub(&parent, count, window, cx))
        }
        Err(why) => back_item.disabled(true).detail(why),
    };
    vec![follow_item, back_item]
}

fn messages_body(
    tab: &Entity<QueryTab>,
    results: &Results,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let tokens = tokens(cx);
    let mut log = v_flex()
        .id("messages")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(&results.log_scroll);
    for (ix, line) in results.lines.iter().enumerate() {
        log = log.child(log_line(tab, ix, line, results.picked == Some(ix), cx));
    }
    if let Some(notice) = &results.notice {
        let mut buttons = Vec::new();
        if notice.error.is_some() {
            buttons.push(
                small_button("go-to-error", None, t!("result.go_to_error").into(), cx).on_click({
                    let tab = tab.clone();
                    move |_, window, cx| tab.update(cx, |tab, cx| tab.go_to_error(window, cx))
                }),
            );
        }
        if let Some(at) = notice.edit_connection {
            buttons.push(
                small_button(
                    "edit-connection",
                    None,
                    t!("safety.edit_connection").into(),
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.edit_active_connection(Some(at), window, cx)
                })),
            );
        }
        if let Some(resume) = &notice.resume {
            buttons.push(
                small_button(
                    "continue",
                    Some(IconName::StepForward),
                    t!("result.continue", number = resume.number).into(),
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.resume(window, cx))),
            );
        }
        if let Some(path) = &notice.reveal {
            let path = path.clone();
            buttons.push(
                small_button(
                    "show-in-finder",
                    None,
                    crate::system::on_linux(
                        t!("export.show_in_finder"),
                        t!("export.show_in_finder_linux"),
                    )
                    .into(),
                    cx,
                )
                .on_click(move |_, _, cx| cx.reveal_path(&path)),
            );
        }
        let (tone, icon) = notice.look.unwrap_or((Tone::Err, MessageIcon::Error));
        log = log.child(div().m(px(8.)).mx(px(10.)).child(message_row(
            "messages-notice",
            tone,
            icon,
            notice.text.clone(),
            notice.detail.clone(),
            buttons,
            cx,
        )));
        if let Some(also) = &notice.also {
            log = log.child(div().m(px(8.)).mx(px(10.)).child(message_row(
                "messages-also",
                Tone::Info,
                MessageIcon::Info,
                also.clone(),
                None,
                Vec::new(),
                cx,
            )));
        }
    }
    if results.has_lines() {
        log.into_any_element()
    } else {
        v_flex().size_full().bg(color(tokens.bg)).into_any_element()
    }
}

/// Time, number, the head of the statement, what came of it.
fn log_line(
    tab: &Entity<QueryTab>,
    ix: usize,
    line: &Line,
    picked: bool,
    cx: &App,
) -> impl IntoElement {
    let tokens = tokens(cx);
    let mono = theme::code_font(cx);
    let code_size = px(theme::code_text_sm(cx));
    let event = line.number.is_none();
    let label: SharedString = format!("{} {}", line.head, line.result).into();
    h_flex()
        .id(("message-line", ix))
        .items_start()
        .gap(px(10.))
        .py(px(4.))
        .px(px(10.))
        .border_b_1()
        .border_color(color(tokens.grid))
        .text_size(px(TEXT_SM))
        .when(picked, |this| this.bg(color(tokens.sel)))
        .test_support()
        .aria_label(label)
        .on_click({
            let tab = tab.clone();
            move |_, window, cx| tab.update(cx, |tab, cx| tab.pick_line(ix, window, cx))
        })
        .child(
            div()
                .w(px(58.))
                .flex_none()
                .text_color(color(tokens.fg2))
                .child(line.time.clone()),
        )
        .child(
            div()
                .w(px(22.))
                .flex_none()
                .text_right()
                .text_color(color(tokens.fg2))
                .child(line.number.map(|n| n.to_string()).unwrap_or_default()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(!event, |this| this.font_family(mono).text_size(code_size))
                .when(event, |this| {
                    this.text_color(color(if line.error { tokens.err } else { tokens.fg2 }))
                })
                .child(line.head.clone()),
        )
        .when(!event, |this| {
            this.child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .text_color(color(if line.error { tokens.err } else { tokens.fg2 }))
                    .child(line.result.clone())
                    .when_some(line.detail.clone(), |this, detail| {
                        this.child(div().text_color(color(tokens.fg2)).child(detail))
                    }),
            )
        })
}
