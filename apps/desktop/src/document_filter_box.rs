//! Filter… of a column of documents: 300 wide under its header. A comparison in a picker, then its
//! values: one, two for `is between`, a list with Add Value. Apply gives the comparison to the tab,
//! which has it written into the FILTER field.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{ConditionProblem, DocumentComparison, FilterKind};
use rust_i18n::t;

use crate::dialog::{self, Confirm, Dismiss};
use crate::document_filter::{self, Op};
use crate::filter_box::WIDTH;
use crate::point_filter::{LeftOut, Values};
use crate::theme::{ICON_SM, TEXT, TEXT_SM, TEXT_XS, code_font, color, tokens};
use crate::ui::button::{Look, off, regular};
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::toggle::Checkbox;
use crate::ui::{self, Size};

const PADDING: f32 = 10.;

pub enum DocumentBoxEvent {
    Apply(DocumentComparison),
    Cancel,
    /// A press outside closed it.
    Dismissed,
}

/// Why a comparison cannot be written into the filter.
pub type Check = Rc<dyn Fn(&DocumentComparison) -> Option<ConditionProblem>>;

/// The column the box is under.
pub struct Setup {
    pub key: SharedString,
    pub type_name: SharedString,
    pub kind: FilterKind,
    /// What the filter says of the key now.
    pub current: Option<DocumentComparison>,
    /// Why a comparison cannot be written, if it cannot.
    pub check: Check,
}

pub struct DocumentFilterBox {
    setup: Setup,
    op: Op,
    match_case: bool,
    /// Of `is between`, until the comparison is chosen from the menu.
    left_out: LeftOut,
    fields: Vec<Entity<InputState>>,
    /// The fields the focus left, or `Enter` was pressed in.
    checked: Vec<bool>,
    menu: Option<Entity<MenuState>>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DocumentBoxEvent> for DocumentFilterBox {}

/// What keeps Apply off.
struct Problem {
    field: usize,
    /// None for a field with nothing in it yet.
    text: Option<SharedString>,
}

impl DocumentFilterBox {
    pub fn new(mut setup: Setup, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (op, values, match_case, left_out) = match setup.current.take() {
            Some(current) => document_filter::op_of(current, setup.kind),
            None => {
                let first = Op::first(setup.kind);
                (first, Vec::new(), false, LeftOut::default())
            }
        };
        let mut this = Self {
            setup,
            op,
            match_case,
            left_out,
            fields: Vec::new(),
            checked: Vec::new(),
            menu: None,
            focus: cx.focus_handle(),
            _subscriptions: Vec::new(),
        };
        this.set_fields(&values, window, cx);
        this
    }

    pub fn op(&self) -> Op {
        self.op
    }

    /// The value fields for the comparison, with `values` in them.
    fn set_fields(&mut self, values: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let wanted = match self.op.values() {
            Values::None => 0,
            Values::One => 1,
            Values::Two => 2,
            Values::Many => values.len().max(1),
        };
        while self.fields.len() < wanted {
            self.push_field(window, cx);
        }
        self.fields.truncate(wanted);
        for (field, value) in self.fields.iter().zip(values) {
            let value = value.clone();
            field.update(cx, |field, cx| field.set_value(value, window, cx));
        }
        self.checked = vec![false; self.fields.len()];
        cx.notify();
    }

    fn push_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.fields.len();
        let field = cx.new(|cx| InputState::new(window, cx));
        self._subscriptions.push(cx.subscribe_in(
            &field,
            window,
            move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.apply(window, cx),
                InputEvent::Blur => {
                    if let Some(checked) = this.checked.get_mut(ix) {
                        *checked = true;
                    }
                    cx.notify();
                }
                InputEvent::Focus => {}
            },
        ));
        self.fields.push(field);
        self.checked.push(false);
    }

    fn add_value(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.push_field(window, cx);
        if let Some(field) = self.fields.last() {
            field.update(cx, |field, cx| field.focus(window, cx));
        }
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match self.fields.first() {
            Some(field) => field.update(cx, |field, cx| field.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
    }

    fn texts(&self, cx: &App) -> Vec<String> {
        let texts = self.fields.iter();
        let texts: Vec<String> = texts
            .map(|field| field.read(cx).value().to_string())
            .collect();
        if self.op.values() != Values::Many {
            return texts;
        }
        // An empty field of a list is one more not filled in, not a value.
        let filled = texts.iter().filter(|text| !text.trim().is_empty());
        let filled: Vec<String> = filled.cloned().collect();
        if filled.is_empty() { texts } else { filled }
    }

    fn comparison(&self, cx: &App) -> Result<DocumentComparison, Problem> {
        let texts = self.texts(cx);
        let comparison =
            document_filter::comparison(self.op, &texts, self.match_case, self.left_out)
                .map_err(|field| Problem { field, text: None })?;
        let said = |field, text: SharedString| Problem {
            field,
            text: Some(text),
        };
        if document_filter::over(self.setup.kind, self.op, &texts) {
            return Err(said(1, t!("filter.over").into()));
        }
        match (self.setup.check)(&comparison) {
            None => Ok(comparison),
            Some(ConditionProblem::Value { field, message }) => Err(said(field, message.into())),
            Some(ConditionProblem::Filter(_)) => {
                Err(said(usize::MAX, t!("document_filter.not_read").into()))
            }
            Some(problem) => Err(said(usize::MAX, problem.to_string().into())),
        }
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.comparison(cx) {
            Ok(comparison) => cx.emit(DocumentBoxEvent::Apply(comparison)),
            Err(problem) => {
                self.checked = vec![true; self.fields.len()];
                if let Some(field) = self.fields.get(problem.field) {
                    field.update(cx, |field, cx| field.focus(window, cx));
                }
                cx.notify();
            }
        }
    }

    fn press_outside(&mut self, cx: &mut Context<Self>) {
        if self.menu.is_none() {
            cx.emit(DocumentBoxEvent::Dismissed);
        }
    }

    fn toggle_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            self.close_menu(window, cx);
            return;
        }
        let ops = Op::of(self.setup.kind, self.op);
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

    fn choose_op(&mut self, op: Op, window: &mut Window, cx: &mut Context<Self>) {
        self.op = op;
        self.left_out = LeftOut::default();
        let kept = self.texts(cx);
        self.set_fields(&kept, window, cx);
        self.focus(window, cx);
    }

    fn render_menu(&self, menu: &Entity<MenuState>, cx: &mut Context<Self>) -> Menu {
        let close = ui::listen(cx, |this: &mut Self, window, cx| {
            this.close_menu(window, cx)
        });
        let ops = Op::of(self.setup.kind, self.op).into_iter().enumerate();
        let items = ops.map(|(ix, op)| {
            MenuItem::new(("document-filter-op-item", ix), op.name())
                .checked(op == self.op)
                .rule_before(op.after_rule())
                .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                    this.close_menu(window, cx);
                    this.choose_op(op, window, cx)
                }))
        });
        let width = WIDTH - 2. * PADDING - 2.;
        Menu::new("document-filter-op-menu", menu, width, close).items(items)
    }

    /// What is wrong with a value, once its field was left or `Enter` pressed; what is about the
    /// whole filter, at once.
    fn problem(&self, cx: &App) -> Option<SharedString> {
        let problem = self.comparison(cx).err()?;
        let left = self.checked.get(problem.field).copied().unwrap_or(true);
        problem.text.filter(|_| left)
    }

    fn field(&self, ix: usize) -> AnyElement {
        let id = SharedString::from(format!("document-filter-value-{ix}"));
        ui::input::input(&self.fields[ix], id, Size::Regular)
            .w_full()
            .into_any_element()
    }
}

fn line(id: &'static str, text: SharedString, ink: Hsla) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .aria_label(text.clone())
        .text_size(px(TEXT_SM))
        .text_color(ink)
        .child(text)
}

impl Render for DocumentFilterBox {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let ready = self.comparison(cx).is_ok();
        let menu = self.menu.clone();
        let op_name: SharedString = self.op.name().into();
        let toggle = ui::listen(cx, |this: &mut Self, window, cx| {
            this.toggle_menu(window, cx)
        });
        let picker = ui::picker::picker(
            "document-filter-op",
            Size::Regular,
            menu.is_some(),
            tokens.bg,
            toggle,
            cx,
        )
        .w_full()
        .accessibility_label(t!("filter.op"))
        .child(ui::picker::value(op_name))
        .child(ui::picker::chevron(cx));
        let picker = div()
            .relative()
            .w_full()
            .child(picker)
            .when_some(menu, |this, menu| {
                this.child(ui::menu::below(self.render_menu(&menu, cx), false))
            });
        let mut body = v_flex().gap(px(8.)).p(px(PADDING)).child(picker);
        for ix in 0..self.fields.len() {
            if ix == 1 && self.op.values() == Values::Two {
                body = body.child(
                    div()
                        .flex_none()
                        .text_size(px(TEXT_SM))
                        .text_color(color(tokens.fg2))
                        .child(t!("filter.and").to_string()),
                );
            }
            body = body.child(self.field(ix));
        }
        if self.op.values() == Values::Many {
            let add = ui::button::small("document-filter-add-value", t!("point_filter.add_value"))
                .ghost()
                .icon(Icon::new(IconName::Plus).size(px(ICON_SM)))
                .on_click(cx.listener(|this, _, window, cx| this.add_value(window, cx)));
            body = body.child(div().child(add));
        }
        if self.op.finds_text() {
            body = body.child(Checkbox::new(
                "document-filter-match-case",
                t!("filter.match_case"),
                self.match_case,
                tokens.bg,
                ui::listen(cx, |this: &mut Self, _, cx| {
                    this.match_case = !this.match_case;
                    cx.notify();
                }),
            ));
        }
        if let Some(text) = self.problem(cx) {
            body = body.child(line("document-filter-problem", text, color(tokens.err)));
        }
        if let Some(text) =
            document_filter::note(self.setup.kind, self.op, self.left_out, &self.setup.key)
        {
            let ink = color(tokens.fg2);
            body = body.child(line("document-filter-note", text.into(), ink));
        }
        let behind = tokens.panel;
        let head = h_flex()
            .id("document-filter-head")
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
                    .child(self.setup.key.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(code_font(cx))
                    .text_size(px(TEXT_XS))
                    .text_color(color(tokens.fg2))
                    .child(self.setup.type_name.clone()),
            );
        let cancel = regular(
            "document-filter-cancel",
            None,
            t!("filter.cancel"),
            Look::Plain,
            behind,
            cx,
        )
        .on_click(cx.listener(|_, _, _, cx| cx.emit(DocumentBoxEvent::Cancel)));
        let apply = regular(
            "document-filter-apply",
            None,
            t!("filter.apply"),
            Look::Primary,
            behind,
            cx,
        );
        let apply =
            off(apply, !ready).on_click(cx.listener(|this, _, window, cx| this.apply(window, cx)));
        v_flex()
            .id("document-filter-box")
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
            .on_action(cx.listener(|_, _: &Dismiss, _, cx| cx.emit(DocumentBoxEvent::Cancel)))
            .on_mouse_down_out(
                cx.listener(|this, _: &MouseDownEvent, _, cx| this.press_outside(cx)),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(head)
            .child(body)
            .child(
                h_flex()
                    .gap(px(6.))
                    .px(px(PADDING))
                    .py(px(8.))
                    .bg(color(behind))
                    .border_t_1()
                    .border_color(color(tokens.line))
                    .child(div().flex_1())
                    .child(cancel)
                    .child(apply),
            )
    }
}
