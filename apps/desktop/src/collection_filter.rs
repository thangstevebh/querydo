//! The strip over the points of a collection: All of or Any of, a chip for each condition and one
//! for the sort, Add Condition, Clear All, and Form · JSON; in JSON, the FILTER field, which is the
//! WHERE field of a table's Data. Under it, what is wrong with the filter, the points the sort
//! leaves out, and a read that stopped at too many points of one value.

use gpui_kit::assets::IconName;
use gpui_kit::base::ObservedElement;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::IndexKind;
use qd_store::CollectionPage;
use rust_i18n::t;

use crate::collection_tab::{BoxAt, CollectionView};
use crate::point_filter;
use crate::table_tab::{self, BarField, FieldLook};
use crate::theme::{self, HIT, ICON, ICON_SM, TEXT, TEXT_SM, color, tokens};
use crate::ui::menu::{Menu, MenuItem};
use crate::ui::segmented::Segmented;
use crate::ui::tooltip::Tooltip;
use crate::ui::{self, Size, Tone, message};
use crate::window::MainWindow;

/// The strip, unless the connection was deleted.
pub fn bar(
    view: &Entity<CollectionView>,
    window: &Window,
    cx: &mut Context<MainWindow>,
) -> Option<AnyElement> {
    let read = view.read(cx);
    if read.is_deleted() || read.page() == CollectionPage::Properties {
        return None;
    }
    let tokens = tokens(cx);
    let json = view.read(cx).is_json();
    let strip = h_flex()
        .id("points-bar")
        .test_support()
        .flex_none()
        .min_w_0()
        .gap(px(6.))
        .px(px(10.))
        .py(px(6.))
        .bg(color(tokens.panel))
        .border_b_1()
        .border_color(color(tokens.line))
        .text_size(px(TEXT_SM))
        .text_color(color(tokens.fg2));
    let mode = mode(view, cx);
    let sort = sort_chip(view, cx);
    let strip = if json {
        let read = view.read(cx);
        let editor = read.json_field().clone();
        let open = read.is_expanded();
        let look = FieldLook {
            which: BarField::Points,
            focused: editor.focus_handle(cx).is_focused(window),
            problem: read.filter_problem().map(|problem| problem.text.clone()),
            open,
            cut: (!open)
                .then(|| table_tab::cut_text(&editor, window, cx))
                .flatten(),
            editor,
            grow: 1.,
        };
        let field = table_tab::field_box(look, cx);
        strip.children(sort).child(field).child(mode)
    } else {
        let count = view.read(cx).form().conditions.len();
        let any = (count >= 2).then(|| any_picker(view, cx));
        let chips: Vec<AnyElement> = view
            .read(cx)
            .chips()
            .into_iter()
            .enumerate()
            .map(|(at, text)| chip(view, at, text.into(), cx))
            .collect();
        let clear = (count > 0).then(|| {
            let view = view.clone();
            ui::button::small("points-clear-all", t!("sort.clear_all"))
                .ghost()
                .flex_none()
                .on_click(move |_, window, cx| {
                    view.update(cx, |view, cx| view.clear_filter(true, window, cx))
                })
        });
        strip
            .flex_wrap()
            .children(any)
            .children(chips)
            .children(sort)
            .child(add_condition(view, "points-add-condition", BoxAt::Add, cx))
            .children(clear)
            .child(div().flex_1())
            .child(mode)
    };
    Some(strip.into_any_element())
}

/// All of or Any of, from two conditions on.
fn any_picker(view: &Entity<CollectionView>, cx: &mut Context<MainWindow>) -> AnyElement {
    let tokens = tokens(cx);
    let read = view.read(cx);
    let any = read.form().any;
    let menu = read.filter.any_menu.clone();
    let label: SharedString = if any {
        t!("point_filter.any_of").into()
    } else {
        t!("point_filter.all_of").into()
    };
    let toggle = {
        let view = view.clone();
        move |window: &mut Window, cx: &mut App| {
            view.update(cx, |view, cx| {
                let menu = match view.filter.any_menu.take() {
                    Some(menu) => {
                        ui::menu::restore_focus(&menu, window, cx);
                        None
                    }
                    None => Some(ui::menu::open(2, Some(any as usize), window, cx)),
                };
                view.set_any_menu(menu, cx);
            })
        }
    };
    let picker = ui::picker::picker(
        "points-any",
        Size::Small,
        menu.is_some(),
        tokens.panel,
        toggle,
        cx,
    )
    .accessibility_label(label.clone())
    .child(div().child(label))
    .child(ui::picker::chevron(cx));
    div()
        .relative()
        .flex_none()
        .child(picker)
        .when_some(menu, |this, menu| {
            let close = {
                let view = view.clone();
                move |window: &mut Window, cx: &mut App| {
                    view.update(cx, |view, cx| {
                        if let Some(menu) = view.filter.any_menu.take() {
                            ui::menu::restore_focus(&menu, window, cx);
                        }
                        view.set_any_menu(None, cx);
                    })
                }
            };
            let choose = |any: bool| {
                let view = view.clone();
                move |window: &mut Window, cx: &mut App| {
                    view.update(cx, |view, cx| {
                        if let Some(menu) = view.filter.any_menu.clone() {
                            ui::menu::restore_focus(&menu, window, cx);
                        }
                        view.set_any(any, cx)
                    })
                }
            };
            let menu = Menu::new("points-any-menu", &menu, 160., close)
                .item(
                    MenuItem::new("points-all-of", t!("point_filter.all_of"))
                        .checked(!any)
                        .on_choose(choose(false)),
                )
                .item(
                    MenuItem::new("points-any-of", t!("point_filter.any_of"))
                        .checked(any)
                        .on_choose(choose(true)),
                );
            this.child(ui::menu::below(menu, false))
        })
        .into_any_element()
}

/// The frame of a chip: an icon, then its text in the code font.
pub(crate) fn chip_frame(
    id: ElementId,
    icon: IconName,
    text: SharedString,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let tokens = tokens(cx);
    h_flex()
        .id(id)
        .test_support()
        .aria_label(text.clone())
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
}

/// × of a chip, with its tooltip.
pub(crate) fn remove(
    id: ElementId,
    label: SharedString,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let name = id.to_string();
    ui::tooltip::around(
        ElementId::Name(format!("{name}-tip").into()),
        ui::button::icon_button(id, IconName::X, ICON_SM, label.clone())
            .ghost()
            .size(px(18.))
            .on_click(on_click),
        Tooltip::new(ElementId::Name(format!("{name}-tooltip").into()), label),
    )
    .into_any_element()
}

/// A condition: a click opens its box under it, × takes it away.
fn chip(
    view: &Entity<CollectionView>,
    at: usize,
    text: SharedString,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let tokens = tokens(cx);
    let read = view.read(cx);
    let open = (read.box_at() == Some(BoxAt::Chip(at)))
        .then(|| read.filter_box().cloned())
        .flatten();
    let label: SharedString = t!("point_filter.remove", condition = text.clone()).into();
    let frame = chip_frame(("point-chip", at).into(), IconName::Funnel, text, cx)
        .cursor_pointer()
        .when(open.is_some(), |chip| {
            chip.border_color(color(tokens.accent))
        })
        .on_mouse_down(MouseButton::Left, {
            let view = view.clone();
            move |event, _, cx| view.update(cx, |view, _| view.press_chip(at, event.position))
        })
        .on_click({
            let view = view.clone();
            move |event, window, cx| {
                let down = match event {
                    ClickEvent::Mouse(event) => Some(event.down.position),
                    _ => None,
                };
                view.update(cx, |view, cx| view.click_chip(at, down, window, cx))
            }
        })
        .child(remove(("point-chip-remove", at).into(), label, {
            let view = view.clone();
            move |_, _, cx| {
                cx.stop_propagation();
                view.update(cx, |view, cx| view.remove_condition(at, cx))
            }
        }));
    div()
        .relative()
        .flex_none()
        .child(frame)
        .when_some(open, |this, open| {
            this.child(crate::filter_box::under(open))
        })
        .into_any_element()
}

/// The key the points are sorted by, with its arrow; × reads them in id order again.
fn sort_chip(view: &Entity<CollectionView>, cx: &mut Context<MainWindow>) -> Option<AnyElement> {
    let order = view.read(cx).order()?.clone();
    let column = point_filter::column_of_key(&order.key).into_owned();
    let (icon, label) = if order.descending {
        (
            IconName::ArrowDown,
            t!("sort.chip_descending", column = column),
        )
    } else {
        (
            IconName::ArrowUp,
            t!("sort.chip_ascending", column = column),
        )
    };
    let remove_label: SharedString = t!("sort.remove", column = column).into();
    let view = view.clone();
    Some(
        chip_frame("point-sort".into(), icon, column.into(), cx)
            .aria_label(SharedString::from(label.into_owned()))
            .child(remove(
                "point-sort-remove".into(),
                remove_label,
                move |_, _, cx| view.update(cx, |view, cx| view.sort(None, None, cx)),
            ))
            .into_any_element(),
    )
}

/// Add Condition, with its box under it when open there.
fn add_condition(
    view: &Entity<CollectionView>,
    id: &'static str,
    at: BoxAt,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let read = view.read(cx);
    let open = (read.box_at() == Some(at))
        .then(|| read.filter_box().cloned())
        .flatten();
    let button = ui::button::small(id, t!("point_filter.add_condition"))
        .ghost()
        .icon(IconName::Plus)
        .on_click({
            let view = view.clone();
            move |_, window, cx| view.update(cx, |view, cx| view.add_condition(window, cx))
        });
    div()
        .relative()
        .flex_none()
        .child(button)
        .when_some(open, |this, open| {
            this.child(crate::filter_box::under(open))
        })
        .into_any_element()
}

/// Form · JSON: Form is off while the form cannot show the JSON field's text, and says why.
fn mode(view: &Entity<CollectionView>, cx: &mut Context<MainWindow>) -> AnyElement {
    let tokens = tokens(cx);
    let read = view.read(cx);
    let json = read.is_json();
    let off = read.form_off(cx);
    let view = view.clone();
    Segmented::new(
        "points-mode",
        json as usize,
        tokens.panel,
        move |ix, window, cx| view.update(cx, |view, cx| view.set_json(ix == 1, window, cx)),
    )
    .choice_off("points-form", t!("point_filter.form"), off)
    .choice("points-json", t!("point_filter.json"))
    .into_any_element()
}

/// The lines under the strip: the filter's problem, the points the sort leaves out, and the
/// read that stopped at too many points of one value.
pub fn lines(view: &Entity<CollectionView>, cx: &mut Context<MainWindow>) -> Vec<AnyElement> {
    let read = view.read(cx);
    let mut lines = Vec::new();
    if read.page() == CollectionPage::Properties {
        return lines;
    }
    if let Some(problem) = read.filter_problem() {
        let text = problem.text.clone();
        lines.push(problem_line("points-filter-problem", text, None, cx));
    }
    if let Some((points, order)) = read.left_out() {
        let date = read
            .info()
            .and_then(|info| info.index(&order.key))
            .is_some_and(|index| index.kind == IndexKind::Datetime);
        let column = point_filter::column_of_key(&order.key);
        let text: SharedString = match (points, date) {
            (1, false) => t!("point_filter.left_out_one", key = column).into(),
            (1, true) => t!("point_filter.left_out_one_date", key = column).into(),
            (_, false) => t!(
                "point_filter.left_out",
                points = crate::result::count(points as usize),
                key = column
            )
            .into(),
            (_, true) => t!(
                "point_filter.left_out_date",
                points = crate::result::count(points as usize),
                key = column
            )
            .into(),
        };
        let button = {
            let view = view.clone();
            ui::button::small("points-clear-sort", t!("sort.clear"))
                .on_click(move |_, _, cx| view.update(cx, |view, cx| view.sort(None, None, cx)))
                .into_any_element()
        };
        lines.push(message::with_fix(
            "points-left-out",
            Tone::Warn,
            None,
            text,
            None,
            Some(button),
            cx,
        ));
    }
    if let Some((key, most)) = view.read(cx).ties() {
        let text: SharedString = t!(
            "point_filter.ties",
            most = crate::result::count(most),
            key = point_filter::column_of_key(key)
        )
        .into();
        let button = add_condition(view, "points-ties-add", BoxAt::Add, cx);
        lines.push(message::with_fix(
            "points-ties",
            Tone::Warn,
            None,
            text,
            None,
            Some(button),
            cx,
        ));
    }
    lines
}

/// Text the app did not send, or what the server said of the filter; `fix` puts it right.
pub(crate) fn problem_line(
    id: &'static str,
    text: SharedString,
    fix: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let tokens = tokens(cx);
    h_flex()
        .id(id)
        .test_support()
        .aria_label(text.clone())
        .flex_none()
        .items_start()
        .gap(px(8.))
        .relative()
        .pl(px(12.))
        .pr(px(10.))
        .pt(px(6.))
        .pb(px(7.))
        .bg(color(tokens.bg))
        .border_b_1()
        .border_color(color(tokens.line))
        .child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .bottom_0()
                .w(px(3.))
                .bg(color(tokens.err)),
        )
        .child(
            Icon::new(IconName::CircleX)
                .size(px(ICON))
                .flex_none()
                .mt(px(1.))
                .text_color(color(tokens.err)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(TEXT))
                .text_color(color(tokens.fg))
                .child(text),
        )
        .children(fix)
        .into_any_element()
}
