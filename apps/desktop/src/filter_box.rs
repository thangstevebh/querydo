//! Filter… of a column: 300 wide under the column's header, or under the chip of its filter. The
//! comparisons of the column's kind in a picker, then the value: a field, the date and time picker
//! for dates and timestamps, two of them for `is between`. `Enter` applies, `Esc` cancels; a value
//! that does not read as the column's kind says why under its field, and Apply is off. What the
//! filter does with the rows is `filter`.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rust_i18n::t;

use crate::date_text;
use crate::dialog::{self, Confirm, Dismiss};
use crate::filter::{Condition, Kind, Op, Problem};
use crate::theme::{HIT_LG, ICON_SM, TEXT, TEXT_SM, TEXT_XS, code_font, color, tokens};
use crate::ui::button::{Look, off, regular};
use crate::ui::date_picker::{DatePicker, DatePickerEvent};
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::toggle::Checkbox;
use crate::ui::{self, Size};

pub const WIDTH: f32 = 300.;
const PADDING: f32 = 10.;

pub enum FilterBoxEvent {
    Apply(Condition),
    /// Clear: the column's filter goes.
    Clear,
    Cancel,
    /// A press outside closed it.
    Dismissed,
}

/// The value fields, the second for `is between`.
enum Fields {
    Typed([Entity<InputState>; 2]),
    Picked([Entity<DatePicker>; 2]),
}

pub struct FilterBox {
    col: usize,
    name: SharedString,
    type_name: SharedString,
    kind: Kind,
    /// The column has a filter: Clear shows.
    had: bool,
    op: Op,
    match_case: bool,
    fields: Fields,
    /// The fields the focus left, or `Enter` was pressed in: what is wrong shows under them.
    checked: [bool; 2],
    menu: Option<Entity<MenuState>>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FilterBoxEvent> for FilterBox {}

impl FilterBox {
    /// Filter… of `col`, whose values are of `kind`, with its filter `current`.
    pub fn new(
        col: usize,
        column: &qd_core::Column,
        kind: Kind,
        current: Option<Condition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let values = current
            .as_ref()
            .map(|current| current.values.clone())
            .unwrap_or_default();
        let value = |ix: usize| values.get(ix).cloned().unwrap_or_default();
        let mut subscriptions = Vec::new();
        let fields = match kind {
            Kind::Moment(picker) => {
                let mut field = |ix: usize, cx: &mut Context<Self>| {
                    let id = if ix == 0 { "filter-low" } else { "filter-high" };
                    let field = cx.new(|cx| DatePicker::new(id, picker, Size::Regular, window, cx));
                    let text = value(ix);
                    if !text.is_empty() {
                        field.update(cx, |field, cx| field.set_text(&text, window, cx));
                    }
                    field
                };
                let fields = [field(0, cx), field(1, cx)];
                for field in &fields {
                    subscriptions.push(cx.subscribe_in(
                        field,
                        window,
                        |this, _, event: &DatePickerEvent, window, cx| match event {
                            DatePickerEvent::Change => cx.notify(),
                            DatePickerEvent::Enter => this.apply(window, cx),
                        },
                    ));
                }
                Fields::Picked(fields)
            }
            _ => {
                let mut field = |ix: usize, cx: &mut Context<Self>| {
                    let text = value(ix);
                    cx.new(|cx| {
                        let field = InputState::new(window, cx);
                        let field = match kind {
                            Kind::Clock => field.placeholder("HH:MM:SS"),
                            _ => field,
                        };
                        field.default_value(text)
                    })
                };
                let fields = [field(0, cx), field(1, cx)];
                for (ix, field) in fields.iter().enumerate() {
                    subscriptions.push(cx.subscribe_in(
                        field,
                        window,
                        move |this, _, event: &InputEvent, window, cx| match event {
                            InputEvent::Change => cx.notify(),
                            InputEvent::PressEnter { .. } => {
                                this.checked[ix] = true;
                                this.apply(window, cx);
                            }
                            InputEvent::Blur => {
                                this.checked[ix] = true;
                                cx.notify();
                            }
                            InputEvent::Focus => {}
                        },
                    ));
                }
                Fields::Typed(fields)
            }
        };
        Self {
            col,
            name: column.name.clone().into(),
            type_name: column.type_name.clone().into(),
            kind,
            had: current.is_some(),
            op: current
                .as_ref()
                .map_or(kind.first_op(), |current| current.op),
            match_case: current.as_ref().is_some_and(|current| current.match_case),
            fields,
            checked: [false; 2],
            menu: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// The keys go to the first value field, or to the box when the comparison takes none.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if self.op.values() == 0 {
            window.focus(&self.focus, cx);
            return;
        }
        match &self.fields {
            Fields::Typed([field, _]) => field.update(cx, |field, cx| field.focus(window, cx)),
            Fields::Picked([field, _]) => window.focus(&field.focus_handle(cx), cx),
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn op(&self) -> Op {
        self.op
    }

    /// The filter of the comparison and values chosen, or what is wrong with them.
    pub fn condition(&self, cx: &App) -> Result<Condition, (usize, Problem)> {
        let texts: Vec<SharedString> = match &self.fields {
            Fields::Typed(fields) => fields.iter().map(|field| field.read(cx).value()).collect(),
            Fields::Picked(fields) => fields.iter().map(|field| field.read(cx).text(cx)).collect(),
        };
        let texts: Vec<&str> = texts.iter().map(|text| text.as_ref()).collect();
        Condition::new(self.col, self.kind, self.op, &texts, self.match_case)
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.condition(cx) {
            Ok(condition) => cx.emit(FilterBoxEvent::Apply(condition)),
            Err(_) => {
                self.checked = [true; 2];
                self.focus(window, cx);
                cx.notify();
            }
        }
    }

    fn cancel(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(FilterBoxEvent::Cancel);
    }

    fn clear(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(FilterBoxEvent::Clear);
    }

    /// A press outside: a menu or a calendar open over the box closes alone, as a press on
    /// them is outside the box too.
    fn press_outside(&mut self, cx: &mut Context<Self>) {
        let calendar = match &self.fields {
            Fields::Picked(fields) => fields.iter().any(|field| field.read(cx).calendar_open()),
            Fields::Typed(_) => false,
        };
        if self.menu.is_some() || calendar {
            return;
        }
        cx.emit(FilterBoxEvent::Dismissed);
    }

    fn toggle_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            self.close_menu(window, cx);
            return;
        }
        let ops = self.kind.ops();
        let checked = ops.iter().position(|op| *op == self.op);
        self.menu = Some(ui::menu::open(ops.len(), checked, window, cx));
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.take() {
            ui::menu::restore_focus(&menu, window, cx);
            cx.notify();
        }
    }

    fn choose(&mut self, op: Op, window: &mut Window, cx: &mut Context<Self>) {
        self.op = op;
        self.checked = [false; 2];
        self.focus(window, cx);
        cx.notify();
    }

    fn render_menu(&self, menu: &Entity<MenuState>, cx: &mut Context<Self>) -> Menu {
        let close = ui::listen(cx, |this: &mut Self, window, cx| {
            this.close_menu(window, cx)
        });
        let items = self.kind.ops().iter().enumerate().map(|(ix, &op)| {
            MenuItem::new(("filter-op-item", ix), op.name())
                .checked(op == self.op)
                .rule_before(op.after_rule(self.kind))
                .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                    this.choose(op, window, cx)
                }))
        });
        Menu::new("filter-op-menu", menu, WIDTH - 2. * PADDING - 2., close).items(items)
    }

    fn field(&self, ix: usize) -> AnyElement {
        match &self.fields {
            Fields::Typed(fields) => {
                let id = if ix == 0 {
                    "filter-low-input"
                } else {
                    "filter-high-input"
                };
                ui::input::input(&fields[ix], id, Size::Regular)
                    .w_full()
                    .into_any_element()
            }
            Fields::Picked(fields) => fields[ix].clone().into_any_element(),
        }
    }

    /// The line under the fields: what is wrong with a typed value, once its field was left or
    /// `Enter` pressed, or the order of the two. The date and time picker says its own.
    fn problem(&self, cx: &App) -> Option<SharedString> {
        let (ix, problem) = self.condition(cx).err()?;
        let shown = match (problem, &self.fields) {
            (Problem::Over, _) => true,
            (Problem::Missing | Problem::Moment(_), _) | (_, Fields::Picked(_)) => false,
            _ => self.checked[ix],
        };
        shown
            .then(|| problem.text(self.kind))
            .flatten()
            .map(Into::into)
    }

    /// Both ends of `is between` count; times are in the offset of the column's values.
    fn note(&self) -> Option<SharedString> {
        if self.op != Op::Between {
            return None;
        }
        Some(match self.kind {
            Kind::Moment(date_text::Kind::Zoned(offset)) => t!(
                "filter.both_ends_zoned",
                offset = date_text::offset_text(offset)
            )
            .into(),
            _ => t!("filter.both_ends").into(),
        })
    }
}

/// Under a column's header or a chip, as a menu is under its picker.
pub fn under(filter_box: impl IntoElement) -> Div {
    div().absolute().top_full().left_0().child(
        deferred(
            anchored()
                .snap_to_window_with_margin(px(8.))
                .child(div().mt(px(2.)).child(filter_box)),
        )
        .with_priority(2),
    )
}

impl Render for FilterBox {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let condition = self.condition(cx);
        let values = self.op.values();
        let menu = self.menu.clone();
        let op_name: SharedString = self.op.name().into();
        let picker = div()
            .relative()
            .w_full()
            .child(
                ui::picker::picker(
                    "filter-op",
                    Size::Regular,
                    menu.is_some(),
                    tokens.bg,
                    ui::listen(cx, |this: &mut Self, window, cx| {
                        this.toggle_menu(window, cx)
                    }),
                    cx,
                )
                .w_full()
                .accessibility_label(t!("filter.op"))
                .child(ui::picker::value(op_name))
                .child(ui::picker::chevron(cx)),
            )
            .when_some(menu, |this, menu| {
                this.child(ui::menu::below(self.render_menu(&menu, cx), false))
            });
        let and = || {
            div()
                .flex_none()
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.fg2))
                .child(t!("filter.and").to_string())
        };
        // Two values with a time do not fit side by side in 300.
        let stacked = matches!(self.kind, Kind::Moment(kind) if kind.has_time());
        let fields = match values {
            0 => None,
            1 => Some(self.field(0)),
            _ if stacked => Some(
                v_flex()
                    .gap(px(6.))
                    .child(self.field(0))
                    .child(and())
                    .child(self.field(1))
                    .into_any_element(),
            ),
            _ => Some(
                h_flex()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().child(self.field(0)))
                    .child(and())
                    .child(div().flex_1().min_w_0().child(self.field(1)))
                    .into_any_element(),
            ),
        };
        let problem = self.problem(cx).map(|text| {
            div()
                .id("filter-problem")
                .test_support()
                .aria_label(text.clone())
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.err))
                .child(text)
        });
        let match_case = (self.kind == Kind::Text && self.op.has_case()).then(|| {
            Checkbox::new(
                "filter-match-case",
                t!("filter.match_case"),
                self.match_case,
                tokens.bg,
                ui::listen(cx, |this: &mut Self, _, cx| {
                    this.match_case = !this.match_case;
                    cx.notify();
                }),
            )
        });
        let note = self.note().map(|text| {
            div()
                .id("filter-note")
                .test_support()
                .aria_label(text.clone())
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.fg2))
                .child(text)
        });
        let behind = tokens.panel;
        let clear: SharedString = t!("filter.clear").into();
        let clear = self.had.then(|| {
            Button::new("filter-clear")
                .ghost()
                .with_size(px(HIT_LG))
                .h(px(HIT_LG))
                .px(px(10.))
                .text_size(px(TEXT))
                .accessibility_label(clear.clone())
                .child(clear)
                .on_click(cx.listener(|this, _, window, cx| this.clear(window, cx)))
        });

        v_flex()
            .id("filter-box")
            .test_support()
            .key_context(dialog::CONTEXT)
            .track_focus(&self.focus)
            .occlude()
            .w(px(WIDTH))
            .bg(color(tokens.bg))
            .border_1()
            .border_color(color(tokens.edge))
            .font_family(cx.theme().font_family.clone())
            .font_weight(FontWeight::NORMAL)
            .text_size(px(TEXT))
            .text_color(color(tokens.fg))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.apply(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.cancel(window, cx)))
            .on_mouse_down_out(
                cx.listener(|this, _: &MouseDownEvent, _, cx| this.press_outside(cx)),
            )
            // Presses inside stay here: under a header, its click sorts.
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .id("filter-head")
                    .h(px(32.))
                    .px(px(PADDING))
                    .gap(px(8.))
                    .bg(color(tokens.panel))
                    .border_b_1()
                    .border_color(color(tokens.line))
                    .child(
                        Icon::new(IconName::Funnel)
                            .size(px(ICON_SM))
                            .flex_none()
                            .text_color(color(tokens.fg2)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.name.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(code_font(cx))
                            .text_size(px(TEXT_XS))
                            .text_color(color(tokens.fg2))
                            .child(self.type_name.clone()),
                    ),
            )
            .child(
                v_flex()
                    .gap(px(8.))
                    .p(px(PADDING))
                    .child(picker)
                    .children(fields)
                    .children(problem)
                    .children(match_case)
                    .children(note),
            )
            .child(
                h_flex()
                    .gap(px(6.))
                    .px(px(PADDING))
                    .py(px(8.))
                    .bg(color(behind))
                    .border_t_1()
                    .border_color(color(tokens.line))
                    .children(clear)
                    .child(div().flex_1())
                    .child(
                        regular(
                            "filter-cancel",
                            None,
                            t!("filter.cancel"),
                            Look::Plain,
                            behind,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
                    )
                    .child(
                        off(
                            regular(
                                "filter-apply",
                                None,
                                t!("filter.apply"),
                                Look::Primary,
                                behind,
                                cx,
                            ),
                            condition.is_err(),
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    ),
            )
    }
}
