//! Computed Column: an expression and the name of its column, for a new row of the Result box or to
//! change one. The app does not check the expression: the server does when the statement runs.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Editor, EditorState, IndentInline, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::DbKind;
use rust_i18n::t;

use crate::dialog::{self, Confirm, Dismiss};
use crate::highlight;
use crate::suggest::{self, CanvasBox, CanvasNames, Suggest};
use crate::theme::{ICON_SM, TEXT, TEXT_SM, code_font, code_text, color, tokens};
use crate::ui::button::{Look, regular};
use crate::ui::{self, Size};

pub const WIDTH: f32 = 420.;
const PADDING: f32 = 10.;
const EXPRESSION_HEIGHT: f32 = 60.;

pub enum ComputedEvent {
    Add { expression: String, name: String },
    Cancel,
}

pub struct ComputedBox {
    /// The row it changes; `None` for a new one.
    row: Option<usize>,
    expression: Entity<EditorState>,
    suggest: Entity<Suggest>,
    name: Entity<InputState>,
    focus: FocusHandle,
    _events: [Subscription; 3],
}

impl EventEmitter<ComputedEvent> for ComputedBox {}

impl ComputedBox {
    pub fn new(
        row: Option<usize>,
        expression: &str,
        name: &str,
        db: DbKind,
        names: CanvasNames,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .soft_wrap(true)
                .language(highlight::language(db));
            editor.set_highlighter_factory(highlight::factory(), cx);
            editor.set_value(expression.to_owned(), window, cx);
            editor
        });
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name.to_owned()));
        let changed = |cx: &mut Context<Self>, event: &InputEvent| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        };
        let suggest = {
            let editor = editor.clone();
            cx.new(|cx| Suggest::of_canvas(editor, db, names, false, cx))
        };
        let events = [
            cx.observe(&suggest, |_, _, cx| cx.notify()),
            cx.subscribe(&editor, move |_, _, event, cx| changed(cx, event)),
            cx.subscribe(&name, move |_, _, event, cx| changed(cx, event)),
        ];
        editor.update(cx, |editor, cx| editor.focus(window, cx));
        Self {
            row,
            expression: editor,
            suggest,
            name,
            focus: cx.focus_handle(),
            _events: events,
        }
    }

    pub fn row(&self) -> Option<usize> {
        self.row
    }

    pub fn expression(&self) -> &Entity<EditorState> {
        &self.expression
    }

    /// The boxes of the canvas as they are now.
    pub fn set_boxes(&self, boxes: Vec<CanvasBox>, cx: &mut Context<Self>) {
        self.suggest
            .update(cx, |suggest, _| suggest.set_boxes(boxes));
    }

    fn typed(&self, cx: &App) -> (String, String) {
        let expression = self.expression.read(cx).value().trim().to_owned();
        (expression, self.name.read(cx).value().trim().to_owned())
    }

    /// `Enter` with one of them missing goes to it.
    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (expression, name) = self.typed(cx);
        if expression.is_empty() {
            self.expression
                .update(cx, |editor, cx| editor.focus(window, cx));
        } else if name.is_empty() {
            self.name.update(cx, |name, cx| name.focus(window, cx));
        } else {
            cx.emit(ComputedEvent::Add { expression, name });
        }
    }
}

impl Render for ComputedBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let title: SharedString = t!("visual.computed.title").into();
        let label = |text: SharedString| {
            div()
                .text_size(px(TEXT_SM))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color(tokens.fg2))
                .child(text)
        };
        let edge = |wrong: bool| color(if wrong { tokens.err } else { tokens.edge });
        let (expression, name) = self.typed(cx);
        let (expression, name) = (expression.is_empty(), name.is_empty());
        // With nothing typed yet, nothing is wrong yet.
        let (no_expression, no_name) = (expression && !name, name && !expression);
        let problem: Option<SharedString> = if no_expression {
            Some(t!("visual.computed.no_expression").into())
        } else if no_name {
            Some(t!("visual.computed.no_name").into())
        } else {
            None
        };
        v_flex()
            .id("computed-box")
            .test_support()
            .aria_label(title.clone())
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
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.add(window, cx)))
            .on_action(cx.listener(|_, _: &Dismiss, _, cx| cx.emit(ComputedEvent::Cancel)))
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if !this.suggest.read(cx).covers(event.position) {
                    cx.emit(ComputedEvent::Cancel);
                }
            }))
            .child(
                h_flex()
                    .h(px(32.))
                    .px(px(PADDING))
                    .gap(px(6.))
                    .bg(color(tokens.panel))
                    .border_b_1()
                    .border_color(color(tokens.line))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(Icon::new(IconName::SquareFunction).size(px(ICON_SM)))
                    .child(title),
            )
            .child(
                v_flex()
                    .gap(px(6.))
                    .p(px(PADDING))
                    .child(label(t!("visual.computed.expression").into()))
                    .child(
                        suggest::keys(div().id("computed-expression"), &self.suggest)
                            .h(px(EXPRESSION_HEIGHT))
                            .border_1()
                            .border_color(edge(no_expression))
                            .font_family(code_font(cx))
                            .text_size(px(code_text(cx)))
                            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                                this.name.update(cx, |name, cx| name.focus(window, cx));
                                cx.stop_propagation();
                            }))
                            .child(Editor::new(&self.expression).appearance(false).size_full())
                            .children(suggest::menu(&self.suggest, "", None, window, cx)),
                    )
                    .child(label(t!("visual.computed.name").into()).mt(px(4.)))
                    .child(
                        ui::input::input(&self.name, "computed-name", Size::Regular)
                            .font_family(code_font(cx))
                            .when(no_name, |input| input.border_color(edge(true))),
                    )
                    .children(problem.map(|text| {
                        div()
                            .id("computed-problem")
                            .test_support()
                            .aria_label(text.clone())
                            .text_size(px(TEXT_SM))
                            .text_color(color(tokens.err))
                            .child(text)
                    }))
                    .child(
                        div()
                            .text_size(px(TEXT_SM))
                            .text_color(color(tokens.fg2))
                            .child(t!("visual.computed.note").to_string()),
                    ),
            )
            .child(
                h_flex()
                    .px(px(PADDING))
                    .py(px(8.))
                    .gap(px(8.))
                    .justify_end()
                    .border_t_1()
                    .border_color(color(tokens.line))
                    .child(
                        regular(
                            "computed-cancel",
                            None,
                            t!("visual.computed.cancel"),
                            Look::Plain,
                            tokens.bg,
                            cx,
                        )
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ComputedEvent::Cancel))),
                    )
                    .child(
                        regular(
                            "computed-add",
                            None,
                            if self.row.is_some() {
                                t!("visual.computed.done")
                            } else {
                                t!("visual.computed.add")
                            },
                            Look::Primary,
                            tokens.bg,
                            cx,
                        )
                        .disabled(expression || name)
                        .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                    ),
            )
    }
}
