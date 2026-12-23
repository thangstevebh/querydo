//! What the Visual tab paints: the boxes, the lines of the joins and the Result box at the zoom of
//! the canvas, the SQL pane beside them, the notices over them. The places are those of
//! [`super::board`].

use gpui_kit::assets::IconName;
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{Editor, Escape, IndentInline, OutdentInline, Redo, Undo};
use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::RelationKind;
use qd_sql::visual::{
    ColumnRef, Condition, FieldValue, Grouping, Operand, Owner, ProblemKind, Query, SourceId, Spot,
    Step, Table, Test, ValueKind, default_name, is_auto, is_ticked, shown_kind,
};
use rust_i18n::t;

use super::board::{self, Area, Curve, FilterLine, Frame, Line, Pos, pos};
use super::join_box::Subject;
use super::{
    CONTEXT, Cell, EditPicked, End, Grab, LeavePicked, MenuFor, Name, NextCell, OuterCanvas, Over,
    Picked, PreviousCell, RemovePicked, SQL_LEAST, State, Visual, VisualEvent, What,
    ZoomCanvasActual, ZoomCanvasIn, ZoomCanvasOut, join_of, words,
};
use crate::properties::Stale;
use crate::safety;
use crate::theme::{
    self, HIT, ICON_SM, TEXT, TEXT_SM, Tokens, code_font, code_text, color, editor_line, tokens,
};
use crate::tree_drag::RowDrag;
use crate::ui::menu::{Menu, MenuItem};
use crate::ui::{self, Tone};

/// A spinner shows after this long.
const SPIN_AFTER: std::time::Duration = std::time::Duration::from_millis(300);
/// The dots of the canvas.
const DOTS: f32 = 16.;
/// Nearer than this they are a gray, not dots.
const DOTS_APART: f32 = 12.;
/// Boxes this far out of sight are drawn too: the room is known one frame late.
const BEYOND: f32 = 160.;

const GRIP: f32 = 26.;
const SHOW: f32 = 46.;
const NAME: f32 = 144.;
const SORT: f32 = 140.;
const GROUP: f32 = 162.;
const FILTER: f32 = 180.;
const REMOVE: f32 = 30.;

impl Visual {
    fn z(&self, value: f32) -> Pixels {
        px(value * self.view.zoom)
    }

    /// An area of the canvas, as a box over it.
    fn put(&self, area: Area) -> Div {
        let at = self.view.to_screen(pos(area.x, area.y));
        div()
            .absolute()
            .left(px(at.x.round()))
            .top(px(at.y.round()))
            .w(self.z(area.w))
            .h(self.z(area.h))
    }

    fn in_sight(&self, area: Area) -> bool {
        let room = self.room();
        let (from, to) = (
            self.view.to_screen(pos(area.x, area.y)),
            self.view.to_screen(pos(area.right(), area.bottom())),
        );
        to.x > -BEYOND && to.y > -BEYOND && from.x < room.x + BEYOND && from.y < room.y + BEYOND
            || room.x == 0.
    }

    // ---- Under the boxes ----

    /// The dots and the lines of the joins; and while something is dragged, the pointer, wherever
    /// it goes.
    fn back(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = tokens(cx);
        let (view, area) = (self.view, self.area.clone());
        let dot = color(tokens.line);
        let mut lines: Vec<(Curve, Hsla, Pixels, bool)> = Vec::new();
        for wire in &self.wires {
            let picked = self.picked == Some(Picked::Join(wire.join));
            let ink = if self.join_is_bad(wire.join) {
                tokens.err
            } else if picked || self.over_line == Some(wire.join) {
                tokens.accent
            } else {
                tokens.fg2
            };
            let width = if picked { 2. } else { 1.5 } * view.zoom.max(0.6);
            lines.extend(wire.curves.iter().map(|curve| {
                let curve = Curve {
                    condition: curve.condition,
                    from: view.to_screen(curve.from),
                    from_bend: view.to_screen(curve.from_bend),
                    to_bend: view.to_screen(curve.to_bend),
                    to: view.to_screen(curve.to),
                };
                (curve, color(ink), px(width), picked)
            }));
        }
        let this = cx.weak_entity();
        canvas(
            move |bounds, window, _| {
                if area.get() != bounds {
                    area.set(bounds);
                    window.request_animation_frame();
                }
            },
            move |bounds, _, window, _| {
                let at = |pos: Pos| bounds.origin + point(px(pos.x), px(pos.y));
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    paint_dots(bounds, view, dot, window);
                    for (curve, ink, width, ends) in &lines {
                        let mut path = PathBuilder::stroke(*width);
                        path.move_to(at(curve.from));
                        path.cubic_bezier_to(at(curve.to), at(curve.from_bend), at(curve.to_bend));
                        if let Ok(path) = path.build() {
                            window.paint_path(path, *ink);
                        }
                        if *ends {
                            for end in [curve.from, curve.to] {
                                let grip = size(px(7.), px(7.));
                                let corner = at(end) - point(px(3.5), px(3.5));
                                window.paint_quad(fill(Bounds::new(corner, grip), *ink));
                            }
                        }
                    }
                });
                let switched = this.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                    let Some(this) = switched
                        .upgrade()
                        .filter(|_| phase == DispatchPhase::Capture)
                    else {
                        return;
                    };
                    let switched = this.read(cx).switched;
                    if switched {
                        this.update(cx, |this, _| this.switched = false);
                        if event.click_count > 1 {
                            cx.stop_propagation();
                        }
                    }
                });
                // Before the click of what is under the pointer, which a drag is not.
                let moved = this.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    let Some(this) = moved.upgrade().filter(|_| phase == DispatchPhase::Capture)
                    else {
                        return;
                    };
                    if this.read(cx).drag.is_none() {
                        return;
                    }
                    let held = event.pressed_button == Some(MouseButton::Left);
                    this.update(cx, |this, cx| {
                        if held {
                            this.drag_to(event.position, cx);
                        } else {
                            this.release(event.position, window, cx);
                        }
                    });
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    let Some(this) = this.upgrade().filter(|_| phase == DispatchPhase::Capture)
                    else {
                        return;
                    };
                    if event.button == MouseButton::Left && this.read(cx).drag.is_some() {
                        this.update(cx, |this, cx| this.release(event.position, window, cx));
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// The kind of each join, on its line.
    fn labels(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let tokens = tokens(cx);
        let query = &self.board.query;
        self.wires
            .iter()
            .filter_map(|wire| {
                let join = join_of(query, wire.join)?;
                let alias = &query.source(wire.join)?.alias;
                let id = wire.join;
                let picked = self.picked == Some(Picked::Join(id));
                let (fill, edge, ink) = match (picked, self.join_is_bad(id)) {
                    (true, _) => (tokens.accent, tokens.accent, tokens.accent_fg),
                    (_, true) => (tokens.bg, tokens.err, tokens.err),
                    _ => (tokens.bg, tokens.edge, tokens.fg),
                };
                let name = words::kind_name(join.kind);
                let label: SharedString =
                    format!("{}: {name}", words::join_title(query, id)).into();
                // Centered on the line, whatever the width of the word.
                let room = Area {
                    x: wire.label.x - 50.,
                    y: wire.label.y - 9.,
                    w: 100.,
                    h: 18.,
                };
                Some(
                    self.put(room)
                        .flex()
                        .justify_center()
                        .child(
                            h_flex()
                                .id(SharedString::from(format!("visual-join-{alias}")))
                                .test_support()
                                .aria_label(label)
                                .aria_selected(picked)
                                .block_mouse_except_scroll()
                                .cursor_pointer()
                                .h_full()
                                .px(self.z(5.))
                                .bg(color(fill))
                                .border_1()
                                .border_color(color(edge))
                                .text_size(self.z(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(color(ink))
                                .child(name)
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_join(id, window, cx)
                                })),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }

    // ---- The boxes ----

    fn table_box(
        &self,
        frame: &Frame,
        over: Option<&ColumnRef>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = tokens(cx);
        let id = frame.id;
        let query = &self.board.query;
        let (Some(source), Some(table)) = (query.source(id), self.table(id)) else {
            return div().into_any_element();
        };
        let base = query.sources.first().is_some_and(|base| base.id == id);
        let sub = board::is_subquery(query, id);
        let picked = self.picked == Some(Picked::Box(id));
        let name: SharedString = words::box_name(query, id).into();
        let rows: Vec<AnyElement> = frame
            .shown()
            .map(|(line, top)| self.box_row(id, &table, line, top, over, cx))
            .collect();
        let list = frame.list();
        let typing = self
            .typing
            .as_ref()
            .filter(|typing| typing.what == What::Alias(id));
        let problem = typing.and_then(|typing| typing.problem.clone());
        let inside = self.inner_trouble.contains(&id);
        let (edge, loose) = if table.missing || frame.note > 0. || inside {
            (tokens.err, frame.note > 0.)
        } else if picked {
            (tokens.accent, false)
        } else {
            (tokens.edge, false)
        };
        let thumb = (frame.most_scroll() > 0.).then(|| {
            let whole = frame.lines.len() as f32 * board::ROW;
            let height = (list.h * list.h / whole).max(18.);
            let top = (list.h - height) * frame.scroll / frame.most_scroll();
            div()
                .absolute()
                .right(self.z(1.))
                .top(self.z(top))
                .w(self.z(4.))
                .h(self.z(height))
                .bg(color(tokens.edge))
        });
        let place = self.board.boxes.get(&id).copied();
        self.put(frame.area)
            .id(SharedString::from(format!("visual-box-{}", source.alias)))
            .test_support()
            .aria_label(name.clone())
            .aria_selected(picked)
            .when(sub, |this| {
                let about = if inside {
                    t!("visual.problem.inner")
                } else {
                    t!("visual.subquery_open")
                };
                this.aria_description(SharedString::from(about))
            })
            .block_mouse_except_scroll()
            .bg(color(tokens.bg))
            .child(self.box_head(id, &table, &source.alias, base, cx))
            .when(frame.note > 0., |this| {
                let text: SharedString = t!("visual.problem.not_joined").into();
                this.child(
                    div()
                        .id(SharedString::from(format!("visual-loose-{}", source.alias)))
                        .test_support()
                        .aria_label(text.clone())
                        .h(self.z(frame.note))
                        .px(self.z(8.))
                        .pt(self.z(4.))
                        .overflow_hidden()
                        .text_size(self.z(11.5))
                        .line_height(self.z(16.))
                        .text_color(color(tokens.err))
                        .child(text),
                )
            })
            .when(frame.find > 0., |this| {
                this.child(self.find_column(id, &source.alias, cx))
            })
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(self.z(list.h))
                    .overflow_hidden()
                    .when(sub, |list| {
                        list.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                if event.click_count == 2 {
                                    cx.stop_propagation();
                                    this.open_subquery(id, window, cx);
                                }
                            }),
                        )
                    })
                    .children(rows)
                    .when(frame.lines.is_empty(), |this| {
                        let text: SharedString = if sub && table.columns.is_empty() {
                            t!("visual.subquery_empty").into()
                        } else {
                            t!("visual.no_column").into()
                        };
                        this.child(
                            div()
                                .id(SharedString::from(format!("visual-empty-{}", source.alias)))
                                .test_support()
                                .aria_label(text.clone())
                                .p(self.z(8.))
                                .text_size(self.z(11.5))
                                .line_height(self.z(16.))
                                .text_color(color(tokens.fg2))
                                .child(text),
                        )
                    })
                    .children(thumb),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .border_1()
                    // The color alone does not say it on a box with something to fix.
                    .when(picked, |this| this.border_2())
                    .when(loose || sub, |this| this.border_dashed())
                    .border_color(color(edge)),
            )
            .when(base, |this| {
                this.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h(self.z(3.))
                        .bg(color(tokens.accent)),
                )
            })
            .children(place.map(|_| {
                div()
                    .id("height")
                    .absolute()
                    .left_0()
                    .bottom(self.z(-2.))
                    .w_full()
                    .h(self.z(6.))
                    .cursor_row_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            let list = this.frames.iter().find(|frame| frame.id == id);
                            if let Some(height) = list.map(|frame| frame.list().h - 1.) {
                                this.press(Grab::Height(id, height), event.position, window, cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
            }))
            .children(problem.map(|text| {
                div()
                    .id(SharedString::from(format!(
                        "visual-alias-problem-{}",
                        source.alias
                    )))
                    .test_support()
                    .aria_label(text.clone())
                    .absolute()
                    .top(self.z(board::HEAD))
                    .left_0()
                    .w_full()
                    .px(self.z(8.))
                    .py(self.z(4.))
                    .bg(color(tokens.bg))
                    .border_1()
                    .border_color(color(tokens.err))
                    .text_size(self.z(11.5))
                    .line_height(self.z(16.))
                    .text_color(color(tokens.err))
                    .child(text)
            }))
            .into_any_element()
    }

    fn box_head(
        &self,
        id: SourceId,
        table: &Table,
        alias: &str,
        base: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = tokens(cx);
        let editable = self.can_edit();
        let sub = board::is_subquery(&self.board.query, id);
        let ink = if table.missing { tokens.err } else { tokens.fg };
        let icon = match base.then_some(self.kind) {
            _ if sub => IconName::Code,
            Some(RelationKind::View | RelationKind::MaterializedView) => IconName::Eye,
            _ => IconName::Table2,
        };
        let typing = self
            .typing
            .as_ref()
            .filter(|typing| typing.what == What::Alias(id));
        let tag = |text: SharedString, ink: u32, edge: u32| {
            div()
                .flex_none()
                .px(self.z(4.))
                .border_1()
                .border_color(color(edge))
                .text_size(self.z(10.5))
                .line_height(self.z(14.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color(ink))
                .child(text)
        };
        h_flex()
            .id("head")
            .h(self.z(board::HEAD))
            .w_full()
            .pl(self.z(8.))
            .pr(self.z(4.))
            .gap(self.z(6.))
            .bg(color(tokens.panel))
            .border_b_1()
            .border_color(color(tokens.line))
            .text_size(self.z(12.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(color(ink))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count == 2 {
                        // The focus of the press would take it from the field again.
                        window.prevent_default();
                        return this.type_in(What::Alias(id), window, cx);
                    }
                    if let Some(place) = this.board.boxes.get(&id).copied() {
                        this.press(Grab::Box(id, place), event.position, window, cx);
                    }
                }),
            )
            .child(
                Icon::new(icon)
                    .size(self.z(13.))
                    .flex_none()
                    .text_color(color(if table.missing {
                        tokens.err
                    } else {
                        tokens.fg2
                    })),
            )
            .when(!sub || typing.is_none(), |head| {
                head.child(
                    div()
                        .id(SharedString::from(format!("visual-name-{alias}")))
                        .test_support()
                        .min_w_0()
                        .truncate()
                        .when(table.missing, |name| name.line_through())
                        .child(table.name.clone()),
                )
            })
            .map(|head| match typing {
                Some(typing) => head.child(self.field(
                    div().flex_1().min_w(self.z(56.)).border_color(color(
                        if typing.problem.is_some() {
                            tokens.err
                        } else {
                            tokens.accent
                        },
                    )),
                    &typing.input,
                    t!("visual.short_name").into(),
                    "visual-alias",
                    cx,
                )),
                None if sub => head.child(div().flex_1()),
                None => head
                    .child(
                        div()
                            .flex_none()
                            .font_family(code_font(cx))
                            .font_weight(FontWeight::NORMAL)
                            .text_size(self.z(11.))
                            .text_color(color(tokens.fg2))
                            .child(alias.to_owned()),
                    )
                    .child(div().flex_1()),
            })
            .when(sub, |head| {
                head.child(tag(t!("visual.subquery").into(), tokens.fg2, tokens.line))
                    .child(self.open_button(id, alias, cx))
            })
            .when(table.missing, |head| {
                head.child(tag(t!("visual.not_found").into(), tokens.err, tokens.err))
            })
            .when(table.columns.len() > board::FIND_OVER, |head| {
                let count = t!("visual.columns.many", count = table.columns.len());
                head.child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::NORMAL)
                        .text_size(self.z(11.))
                        .text_color(color(tokens.fg2))
                        .child(count.to_string()),
                )
            })
            .map(|head| {
                if base {
                    return head
                        .child(tag(t!("visual.base").into(), tokens.fg2, tokens.line))
                        .child(div().w(self.z(2.)));
                }
                let name = words::box_name(&self.board.query, id);
                head.child(self.cross(
                    format!("visual-remove-{alias}"),
                    t!("visual.remove", name = name).into(),
                    editable,
                    cx.listener(move |this, _, window, cx| this.remove_box(id, window, cx)),
                    cx,
                ))
            })
            .into_any_element()
    }

    /// Open on the head of a subquery box: into its canvas.
    fn open_button(&self, id: SourceId, alias: &str, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let hover = color(tokens.hover);
        let open = BaseButton::new(SharedString::from(format!("visual-open-{alias}")))
            .focusable(false)
            .accessibility_label(SharedString::from(t!("visual.open_subquery")))
            .flex_none()
            .h(self.z(18.))
            .pl(self.z(5.))
            .pr(self.z(2.))
            .gap(self.z(1.))
            .border_1()
            .border_color(color(tokens.edge))
            .bg(color(tokens.bg))
            .text_size(self.z(11.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(color(tokens.fg))
            .hover(move |style| style.bg(hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| this.open_subquery(id, window, cx)))
            .child(SharedString::from(t!("visual.open")))
            .child(
                Icon::new(IconName::ChevronRight)
                    .size(self.z(11.))
                    .flex_none(),
            );
        let of = |part: &str| SharedString::from(format!("visual-open-{part}-{alias}"));
        let tip = ui::tooltip::Tooltip::new(of("tip"), t!("visual.open_subquery").into_owned())
            .keys("enter");
        ui::tooltip::around(of("around"), open, tip).into_any_element()
    }

    /// The × of a box or of a row of the Result box.
    fn cross(
        &self,
        id: String,
        label: SharedString,
        editable: bool,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> AnyElement {
        let tokens = tokens(cx);
        let hover = color(tokens.hover);
        BaseButton::new(SharedString::from(id))
            .focusable(false)
            .accessibility_label(label)
            .disabled(!editable)
            .flex_none()
            .size(self.z(20.))
            .text_color(color(tokens.fg2))
            .hover(move |style| style.bg(hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(on_click)
            .child(Icon::new(IconName::X).size(self.z(12.)))
            .into_any_element()
    }

    /// The field typed in, where the text it changes is.
    fn field(
        &self,
        place: Div,
        input: &Entity<gpui_kit::component::input::InputState>,
        label: SharedString,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        place
            .h(self.z(20.))
            .border_1()
            .bg(color(tokens(cx).bg))
            .flex()
            .items_center()
            .font_family(code_font(cx))
            .font_weight(FontWeight::NORMAL)
            .text_size(self.z(11.5))
            // A press in the field is the field's, not the box's.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                this.stop_typing(false, window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                this.next_name(true, window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                this.next_name(false, window, cx);
                cx.stop_propagation();
            }))
            .child(Styled::px(
                Styled::text_size(
                    Styled::h(
                        gpui_kit::component::input::Input::new(input)
                            .id(id)
                            .aria_label(label)
                            .appearance(false),
                        self.z(18.),
                    ),
                    self.z(11.5),
                ),
                self.z(4.),
            ))
            .into_any_element()
    }

    /// Find column of a long box. Only the one being used is a field: a canvas of ten long tables
    /// is dragged and scrolled with the others as plain text.
    fn find_column(&self, id: SourceId, alias: &str, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let label: SharedString = t!("visual.find_column").into();
        let test_id = SharedString::from(format!("visual-find-{alias}"));
        let icon = Icon::new(IconName::Search)
            .size(self.z(12.))
            .flex_none()
            .text_color(color(tokens.fg2));
        let place = h_flex()
            .w_full()
            .h(self.z(22.))
            .px(self.z(6.))
            .gap(self.z(6.))
            .border_1()
            .border_color(color(tokens.line))
            .bg(color(tokens.bg))
            .text_size(self.z(11.5));
        let field = match self.finds.get(&id) {
            Some(find) => place
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .capture_action(cx.listener(move |this, _: &Escape, window, cx| {
                    this.finds.remove(&id);
                    window.focus(&this.focus, cx);
                    this.lay_out(cx);
                    cx.notify();
                    cx.stop_propagation();
                }))
                .child(icon)
                .child(Styled::px(
                    Styled::text_size(
                        Styled::h(
                            gpui_kit::component::input::Input::new(&find.input)
                                .id(test_id)
                                .aria_label(label)
                                .appearance(false),
                            self.z(20.),
                        ),
                        self.z(11.5),
                    ),
                    px(0.),
                ))
                .into_any_element(),
            None => place
                .id(test_id)
                .test_support()
                .aria_label(label.clone())
                .cursor_text()
                .text_color(color(tokens.fg2))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.finish(window, cx);
                        this.find_in(id, window, cx);
                    }),
                )
                .child(icon)
                .child(label)
                .into_any_element(),
        };
        h_flex()
            .h(self.z(board::FIND))
            .w_full()
            .px(self.z(8.))
            .border_b_1()
            .border_color(color(tokens.grid))
            .child(field)
            .into_any_element()
    }

    fn box_row(
        &self,
        id: SourceId,
        table: &Table,
        line: &Line,
        top: f32,
        over: Option<&ColumnRef>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = tokens(cx);
        let row = h_flex()
            .absolute()
            .left_0()
            .top(self.z(top))
            .w_full()
            .h(self.z(board::ROW))
            .px(self.z(8.))
            .gap(self.z(6.));
        let (name, kind, gone) = match line {
            Line::Used | Line::All => {
                let text: SharedString = match line {
                    Line::Used => t!("visual.used").into(),
                    _ => t!("visual.all_columns").into(),
                };
                return row
                    .text_size(self.z(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color(tokens.fg2))
                    .child(text)
                    .into_any_element();
            }
            Line::Column(ix) => match table.columns.get(*ix) {
                Some(column) => (&column.name, &column.type_name, table.missing),
                None => return row.into_any_element(),
            },
            Line::Gone(name) => (name, &String::new(), true),
        };
        let column = ColumnRef::new(id, name);
        let used = self.uses.get(&column).copied().unwrap_or_default();
        let ticked = is_ticked(&self.board.query, &column);
        let marks = self.marks.get(&id);
        let is_primary = marks.is_some_and(|marks| marks.primary.contains(name));
        let is_foreign = marks.is_some_and(|marks| marks.foreign.contains(name));
        let label: SharedString = words::column(&self.board.query, &column).into();
        let ink = if gone { tokens.err } else { tokens.fg };
        let landing = over == Some(&column);
        let hover = color(tokens.hover);
        let icon = |icon: IconName| {
            Icon::new(icon)
                .size(self.z(11.))
                .flex_none()
                .text_color(color(tokens.fg2))
        };
        let pressed = column.clone();
        let sub = board::is_subquery(&self.board.query, id);
        row.id(SharedString::from(format!("visual-column-{label}")))
            .test_support()
            .aria_label(format!("{label} {kind}"))
            .aria_toggled(ui::toggle::toggled(ticked))
            .font_family(code_font(cx))
            .text_size(self.z(11.5))
            .text_color(color(ink))
            .when(used.joined, |row| row.bg(color(tokens.sel)))
            .when(!used.joined, |row| row.hover(move |style| style.bg(hover)))
            .when(landing, |row| {
                row.bg(color(tokens.sel_strong))
                    .border_1()
                    .border_color(color(tokens.accent))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.press(Grab::Column(pressed.clone()), event.position, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if this.dragged {
                    return;
                }
                if sub && event.click_count() >= 2 {
                    return this.open_from_column(&column, window, cx);
                }
                this.toggle_column(&column, window, cx);
            }))
            .child(self.check(ticked, tokens))
            .when(is_primary, |row| row.child(icon(IconName::KeyRound)))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(gone, |name| name.line_through())
                    .child(name.clone()),
            )
            .when(is_foreign && !is_primary, |row| {
                row.child(icon(IconName::Link))
            })
            .when(used.filtered, |row| row.child(icon(IconName::Funnel)))
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .max_w(self.z(120.))
                    .truncate()
                    .text_size(self.z(10.5))
                    .text_color(color(if gone { tokens.err } else { tokens.fg2 }))
                    .child(if gone && !table.missing {
                        SharedString::from(t!("visual.column_gone"))
                    } else {
                        kind.clone().into()
                    }),
            )
            .into_any_element()
    }

    fn check(&self, on: bool, tokens: &Tokens) -> Div {
        div()
            .size(self.z(12.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .border_color(color(if on { tokens.accent } else { tokens.edge }))
            .bg(color(if on { tokens.accent } else { tokens.bg }))
            .when(on, |mark| {
                mark.child(
                    Icon::new(IconName::Check)
                        .size(self.z(9.))
                        .text_color(color(tokens.accent_fg)),
                )
            })
    }

    // ---- The Result box ----

    /// A cell of a row, or a field of the head: a box with a border, red when wrong.
    fn cell_box(
        &self,
        id: impl Into<ElementId>,
        picked: bool,
        wrong: bool,
        editable: bool,
        cx: &App,
    ) -> BaseButton {
        let tokens = tokens(cx);
        let edge = if wrong {
            tokens.err
        } else if picked {
            tokens.accent
        } else {
            tokens.line
        };
        BaseButton::new(id)
            .focusable(false)
            .disabled(!editable)
            .w_full()
            .h(self.z(20.))
            .px(self.z(6.))
            .gap(self.z(5.))
            .justify_start()
            .overflow_hidden()
            .border_1()
            .border_color(color(edge))
            .bg(color(tokens.bg))
            .text_size(self.z(11.5))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
    }

    /// The mark of a cell that opens a menu.
    fn opens(&self, cx: &App) -> Icon {
        Icon::new(IconName::ChevronDown)
            .size(self.z(11.))
            .flex_none()
            .text_color(color(tokens(cx).fg2))
    }

    /// A small tag in a cell: `auto`, `after Group`.
    fn chip(&self, text: SharedString, cx: &App) -> Div {
        let tokens = tokens(cx);
        div()
            .flex_none()
            .px(self.z(4.))
            .text_size(self.z(10.))
            .line_height(self.z(14.))
            .border_1()
            .border_color(color(tokens.line))
            .text_color(color(tokens.fg2))
            .font_family(cx.theme().font_family.clone())
            .child(text)
    }

    /// The menu of a cell, under it.
    fn cell_menu(&self, of: &MenuFor, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (open, state) = self.menu.as_ref()?;
        if open != of {
            return None;
        }
        let close = ui::listen(cx, |this: &mut Self, window, cx| {
            this.close_menu(window, cx)
        });
        let menu = match of.clone() {
            MenuFor::Sort(ix) => {
                let field = self.board.query.fields.get(ix)?;
                let now = field.sort.map(|sort| sort.descending);
                let item = |id: &'static str, label: SharedString, to: Option<bool>| {
                    MenuItem::new(id, label)
                        .checked(now == to)
                        .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                            this.sort_row(ix, to, window, cx)
                        }))
                };
                Menu::new("visual-sort-menu", state, 160., close)
                    .item(item(
                        "sort-ascending",
                        t!("visual.sort.ascending").into(),
                        Some(false),
                    ))
                    .item(item(
                        "sort-descending",
                        t!("visual.sort.descending").into(),
                        Some(true),
                    ))
                    .item(item("sort-none", t!("visual.sort.none").into(), None))
            }
            MenuFor::Group(ix) => {
                let query = &self.board.query;
                let field = query.fields.get(ix)?;
                let kind = match &field.value {
                    FieldValue::Column(column) => {
                        self.target.as_ref().map_or(ValueKind::Unknown, |target| {
                            words::kind_of(query, column, target.dialect)
                        })
                    }
                    FieldValue::Expression(_) => ValueKind::Unknown,
                };
                let dates = matches!(
                    kind,
                    ValueKind::Date | ValueKind::DateTime | ValueKind::Instant | ValueKind::Unknown
                );
                let numbers = matches!(kind, ValueKind::Number | ValueKind::Unknown);
                // An auto row is checked as what its cell says.
                let now = if is_auto(query, ix) {
                    super::grouping_index(&Grouping::GroupBy)
                } else {
                    super::grouping_index(&field.group)
                };
                let items = (0..super::GROUPINGS).map(|at| {
                    let group = super::grouping_at(at);
                    let off = match group {
                        Grouping::Day | Grouping::Month | Grouping::Year => !dates,
                        Grouping::Sum | Grouping::Avg => !numbers,
                        _ => false,
                    };
                    let label = match &group {
                        Grouping::None => format!("— {}", t!("visual.group.no_grouping")).into(),
                        Grouping::CountIf(_) => t!("visual.group.count_if_menu").into(),
                        other => words::grouping_name(other),
                    };
                    let item = MenuItem::new(SharedString::from(format!("group-item-{at}")), label)
                        .checked(at == now)
                        .disabled(off)
                        .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                            this.group_row(ix, super::grouping_at(at), window, cx)
                        }));
                    match at {
                        1 => item.section(t!("visual.group.group_section")),
                        5 => item.section(t!("visual.group.total_section")),
                        _ => item,
                    }
                });
                Menu::new("visual-group-menu", state, 200., close)
                    .full()
                    .items(items)
            }
            MenuFor::Any(path) => {
                let query = &self.board.query;
                let any = match path.as_slice() {
                    [] => query.filter.any,
                    _ => match board::condition_at(&query.filter, &path) {
                        Some(Condition::Group(group)) => group.any,
                        _ => return None,
                    },
                };
                let item = |id: &'static str, label: SharedString, to: bool| {
                    let path = path.clone();
                    MenuItem::new(id, label)
                        .checked(any == to)
                        .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                            this.set_any(&path, to, window, cx)
                        }))
                };
                let mut menu = Menu::new("visual-any-menu", state, 160., close)
                    .item(item(
                        "any-all",
                        t!("visual.filter_box.all_of").into(),
                        false,
                    ))
                    .item(item("any-any", t!("visual.filter_box.any_of").into(), true));
                if !path.is_empty() {
                    let path = path.clone();
                    menu = menu.item(
                        MenuItem::new("any-remove", t!("visual.filter_box.remove_group"))
                            .rule_before(true)
                            .danger(true)
                            .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                                this.remove_filter_item(&path, window, cx)
                            })),
                    );
                }
                menu
            }
        };
        Some(ui::menu::below(menu, false).into_any_element())
    }

    fn result_box(&self, over: Option<usize>, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let query = &self.board.query;
        let shown = query.fields.iter().filter(|field| field.show).count();
        let columns = match shown {
            1 => t!("visual.columns.one"),
            _ => t!("visual.columns.many", count = shown),
        };
        let count: SharedString = if query.is_grouped() {
            t!("visual.result.grouped", columns = columns).into()
        } else {
            columns.into()
        };
        let notes = board::row_notes(&self.problems, &self.warnings);
        let head_notes = board::head_notes(&self.problems);
        let title: SharedString = t!("visual.result.title").into();
        let hint: SharedString = t!("visual.result.hint").into();
        let head = |width: f32, text: SharedString| {
            div()
                .flex_none()
                .w(self.z(width))
                .px(self.z(4.))
                .child(text)
        };
        let mut rows = v_flex().w_full();
        let mut top = board::rows_top(head_notes.len());
        let mut gap_at = top;
        for ix in 0..query.fields.len() {
            if over == Some(ix) {
                gap_at = top;
            }
            top += board::RESULT_ROW;
            rows = rows.child(self.result_row(ix, cx));
            if let Some(note) = notes.get(&ix) {
                top += note.height();
                rows = rows.child(self.result_note(ix, note, cx));
            }
        }
        if over == Some(query.fields.len()) {
            gap_at = top;
        }
        let editable = self.can_edit();
        self.put(self.result_area())
            .id("visual-result")
            .test_support()
            .aria_label(format!("{title}, {count}"))
            .block_mouse_except_scroll()
            .bg(color(tokens.bg))
            .border_1()
            .border_color(color(tokens.edge))
            .text_size(self.z(12.))
            .child(
                h_flex()
                    .id("head")
                    .h(self.z(board::RESULT_HEAD))
                    .w_full()
                    .px(self.z(8.))
                    .gap(self.z(8.))
                    .bg(color(tokens.panel))
                    .border_b_1()
                    .border_color(color(tokens.line))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            let place = this.board.result;
                            this.press(Grab::Result(place), event.position, window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .text_size(self.z(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(div().text_color(color(tokens.fg2)).child(count))
                    .child(div().flex_1())
                    .child(self.distinct_box(editable, cx))
                    .child(self.number_field(What::Limit, editable, cx))
                    .child(self.number_field(What::Offset, editable, cx)),
            )
            .children(head_notes.iter().enumerate().map(|(at, problem)| {
                let text = self
                    .target
                    .as_ref()
                    .map(|target| words::note(query, problem, target))
                    .unwrap_or_default();
                div()
                    .id(("visual-head-problem", at))
                    .test_support()
                    .aria_label(text.clone())
                    .w_full()
                    .h(self.z(board::RESULT_MESSAGE))
                    .px(self.z(8.))
                    .pt(self.z(3.))
                    .truncate()
                    .text_size(self.z(11.5))
                    .text_color(color(tokens.err))
                    .child(text)
            }))
            .child(
                h_flex()
                    .h(self.z(board::RESULT_COLUMNS))
                    .w_full()
                    .border_b_1()
                    .border_color(color(tokens.line))
                    .text_size(self.z(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(tokens.fg2))
                    .child(head(GRIP, SharedString::default()))
                    .child(head(SHOW, t!("visual.result.show").into()))
                    .child(
                        div()
                            .flex_1()
                            .px(self.z(8.))
                            .child(t!("visual.result.column").to_string()),
                    )
                    .child(head(NAME, t!("visual.result.name").into()))
                    .child(head(SORT, t!("visual.result.sort").into()))
                    .child(head(GROUP, t!("visual.result.group").into()))
                    .child(head(FILTER, t!("visual.result.filter").into()))
                    .child(head(REMOVE, SharedString::default())),
            )
            .child(rows)
            .child(
                h_flex()
                    .h(self.z(board::RESULT_FOOT))
                    .px(self.z(8.))
                    .gap(self.z(12.))
                    .child(
                        div()
                            .id("visual-result-hint")
                            .test_support()
                            .aria_label(hint.clone())
                            .min_w_0()
                            .truncate()
                            .text_color(color(tokens.fg2))
                            .child(hint),
                    )
                    .child(
                        BaseButton::new("visual-add-computed")
                            .focusable(false)
                            .accessibility_label(SharedString::from(t!(
                                "visual.computed.add_column"
                            )))
                            .disabled(!editable)
                            .h(self.z(22.))
                            .px(self.z(6.))
                            .gap(self.z(4.))
                            .text_color(color(tokens.fg2))
                            .hover(|style| style.text_color(color(tokens.fg)))
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_computed(None, window, cx)
                            }))
                            .child(Icon::new(IconName::Plus).size(self.z(12.)))
                            .child(t!("visual.computed.add_column").to_string()),
                    ),
            )
            .when(over.is_some(), |this| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(self.z(gap_at) - px(1.))
                        .w_full()
                        .h(px(2.))
                        .bg(color(tokens.accent)),
                )
            })
            .into_any_element()
    }

    /// Distinct rows of the head: dim while the query groups.
    fn distinct_box(&self, editable: bool, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let query = &self.board.query;
        let on = query.distinct;
        let off = !on && query.is_grouped();
        let label: SharedString = t!("visual.result.distinct").into();
        BaseButton::new("visual-distinct")
            .focusable(false)
            .accessibility_label(label.clone())
            .aria_toggled(ui::toggle::toggled(on))
            .disabled(!editable || off)
            .when(off, |button| button.opacity(0.45))
            .h(self.z(22.))
            .gap(self.z(6.))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(cx.listener(|this, _, window, cx| this.toggle_distinct(window, cx)))
            .child(self.check(on, tokens))
            .child(label)
            .into_any_element()
    }

    /// Limit or Offset of the head: digits; Offset is dim while there is no Limit.
    fn number_field(&self, what: What, editable: bool, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let query = &self.board.query;
        let (label, value, spot, id, field_id): (SharedString, _, _, &'static str, &'static str) =
            match what {
                What::Limit => (
                    t!("visual.result.limit").into(),
                    query.limit,
                    Spot::Limit,
                    "visual-limit",
                    "visual-limit-field",
                ),
                _ => (
                    t!("visual.result.offset").into(),
                    query.offset,
                    Spot::Offset,
                    "visual-offset",
                    "visual-offset-field",
                ),
            };
        let off = what == What::Offset && query.limit.is_none() && query.offset.is_none();
        let wrong = self
            .problems
            .iter()
            .any(|problem| problem.at.path.is_empty() && problem.at.spot == spot);
        let typing = self.typing.as_ref().filter(|typing| typing.what == what);
        let field = match typing {
            Some(typing) => self.field(
                div().w(self.z(52.)).border_color(color(tokens.accent)),
                &typing.input,
                label.clone(),
                field_id,
                cx,
            ),
            None => {
                let text: SharedString = value
                    .map(|value| value.to_string())
                    .unwrap_or_default()
                    .into();
                div()
                    .w(self.z(52.))
                    .child(
                        self.cell_box(id, false, wrong, editable && !off, cx)
                            .accessibility_label(label.clone())
                            .aria_value(text.clone())
                            .cursor_text()
                            .font_family(code_font(cx))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.type_in(what, window, cx)
                            }))
                            .child(text),
                    )
                    .into_any_element()
            }
        };
        h_flex()
            .gap(self.z(6.))
            .when(off, |row| row.opacity(0.45))
            .child(label)
            .child(field)
            .into_any_element()
    }

    fn result_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let query = &self.board.query;
        let Some(field) = query.fields.get(ix) else {
            return div().into_any_element();
        };
        let label: SharedString = words::field_label(query, ix).into();
        let picked = self.picked == Some(Picked::Row(ix));
        let at = |cell: Cell| picked && self.cell == cell;
        let gone = match &field.value {
            FieldValue::Column(column) => self
                .table(column.source)
                .is_none_or(|table| table.missing || table.column(&column.column).is_none()),
            FieldValue::Expression(_) => false,
        };
        let computed = matches!(field.value, FieldValue::Expression(_));
        let ink = match (gone, field.show) {
            (true, _) => tokens.err,
            (_, false) => tokens.fg2,
            _ => tokens.fg,
        };
        let show = field.show;
        let editable = self.can_edit();
        let wrong = |kinds: &dyn Fn(&ProblemKind) -> bool, spot: Spot| {
            self.problems.iter().any(|problem| {
                problem.at.path.is_empty() && problem.at.spot == spot && kinds(&problem.kind)
            })
        };
        let typing = self
            .typing
            .as_ref()
            .filter(|typing| typing.what == What::Name(ix));
        let name_label: SharedString = t!("visual.result.name_of", name = label).into();
        let name_wrong = wrong(
            &|kind| matches!(kind, ProblemKind::NoName | ProblemKind::DuplicateName(_)),
            Spot::Field(ix),
        );
        let name: AnyElement = match typing {
            Some(typing) => self.field(
                div().w_full().border_color(color(tokens.accent)),
                &typing.input,
                name_label,
                "visual-name",
                cx,
            ),
            None if !show => div()
                .px(self.z(6.))
                .text_color(color(tokens.fg2))
                .child("—")
                .into_any_element(),
            None => {
                let given = field.name.trim();
                let (text, ink) = if given.is_empty() {
                    (default_name(field), tokens.fg2)
                } else {
                    (given.to_owned(), tokens.fg)
                };
                let edge = if name_wrong {
                    tokens.err
                } else if at(Cell::Name) {
                    tokens.accent
                } else {
                    tokens.line
                };
                h_flex()
                    .id(("visual-name", ix))
                    .test_support()
                    .aria_label(name_label)
                    .aria_value(text.clone())
                    .w_full()
                    .h(self.z(20.))
                    .px(self.z(6.))
                    .border_1()
                    .border_color(color(edge))
                    .bg(color(tokens.bg))
                    .cursor_text()
                    .font_family(code_font(cx))
                    .text_size(self.z(11.5))
                    .text_color(color(ink))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();
                            this.type_in(What::Name(ix), window, cx);
                        }),
                    )
                    .child(div().min_w_0().truncate().child(text))
                    .into_any_element()
            }
        };
        let unsorted = self.sorts_nothing();
        let sort_text: SharedString = match field.sort {
            _ if unsorted => t!("visual.sort.needs_limit").into(),
            Some(sort) if sort.descending => {
                t!("visual.sort.descending_rank", rank = sort.rank).into()
            }
            Some(sort) => t!("visual.sort.ascending_rank", rank = sort.rank).into(),
            None => "—".into(),
        };
        let sort_open = self.menu_open() == Some(&MenuFor::Sort(ix));
        let sort_wrong = wrong(
            &|kind| {
                matches!(
                    kind,
                    ProblemKind::SortNotGrouped | ProblemKind::DistinctSortHidden
                )
            },
            Spot::Field(ix),
        );
        let sort = div()
            .relative()
            .w_full()
            .child(ui::button::closes_by_press(
                self.cell_box(
                    ("visual-sort", ix),
                    at(Cell::Sort),
                    sort_wrong,
                    editable && !unsorted,
                    cx,
                )
                .accessibility_label(SharedString::from(t!(
                    "visual.result.sort_of",
                    name = label
                )))
                .aria_value(sort_text.clone())
                .when(field.sort.is_none() || unsorted, |cell| {
                    cell.text_color(color(tokens.fg2))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.pick_cell(ix, Cell::Sort, cx);
                    this.open_menu(MenuFor::Sort(ix), window, cx);
                }))
                .children(field.sort.filter(|_| !unsorted).map(|sort| {
                    let arrow = if sort.descending {
                        IconName::ArrowDown
                    } else {
                        IconName::ArrowUp
                    };
                    Icon::new(arrow).size(self.z(11.)).flex_none()
                }))
                .child(div().flex_1().min_w_0().truncate().child(sort_text))
                .when(!unsorted, |cell| cell.child(self.opens(cx))),
                sort_open,
                ui::listen(cx, |this: &mut Self, window, cx| {
                    this.close_menu(window, cx)
                }),
            ))
            .children(self.cell_menu(&MenuFor::Sort(ix), cx));
        let auto = is_auto(query, ix);
        let group_text: SharedString = match &field.group {
            Grouping::None if auto => words::grouping_name(&Grouping::GroupBy),
            Grouping::None => "—".into(),
            other => words::grouping_name(other),
        };
        let count_if: Option<SharedString> = match &field.group {
            Grouping::CountIf(test) => {
                Some(words::test_text(query, test, self.count_if_kind(ix)).into())
            }
            _ => None,
        };
        let group_value: SharedString = match &count_if {
            Some(test) => format!("{group_text} {test}").into(),
            None if auto => format!("{group_text} {}", t!("visual.group.auto")).into(),
            None => group_text.clone(),
        };
        let group_wrong = wrong(
            &|kind| {
                matches!(
                    kind,
                    ProblemKind::NotNumber | ProblemKind::NotDate | ProblemKind::ListUnsupported
                )
            },
            Spot::Field(ix),
        ) || wrong(&|_| true, Spot::CountIf(ix));
        let group_open = self.menu_open() == Some(&MenuFor::Group(ix));
        let group = div()
            .relative()
            .w_full()
            .child(ui::button::closes_by_press(
                self.cell_box(
                    ("visual-group", ix),
                    at(Cell::Group),
                    group_wrong,
                    editable,
                    cx,
                )
                .accessibility_label(SharedString::from(t!(
                    "visual.result.group_of",
                    name = label
                )))
                .aria_value(group_value)
                .when(field.group == Grouping::None && !auto, |cell| {
                    cell.text_color(color(tokens.fg2))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.pick_cell(ix, Cell::Group, cx);
                    this.open_menu(MenuFor::Group(ix), window, cx);
                }))
                .child(div().flex_none().child(group_text))
                .when(auto, |cell| {
                    cell.child(self.chip(t!("visual.group.auto").into(), cx))
                })
                .children(count_if.map(|test| {
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(code_font(cx))
                        .child(test)
                }))
                .child(div().flex_1())
                .child(self.opens(cx)),
                group_open,
                ui::listen(cx, |this: &mut Self, window, cx| {
                    this.close_menu(window, cx)
                }),
            ))
            .children(self.cell_menu(&MenuFor::Group(ix), cx));
        let filter_text: Option<SharedString> = field.filter.as_ref().map(|test| {
            let kind = self.target.as_ref().map_or(ValueKind::Unknown, |target| {
                shown_kind(query, ix, target.dialect)
            });
            words::test_text(query, test, kind).into()
        });
        let after_group = field.filter.is_some() && field.group.is_total();
        let filter_value: SharedString = match (&filter_text, after_group) {
            (Some(text), true) => format!("{text} {}", t!("visual.result.after_group")).into(),
            (Some(text), false) => text.clone(),
            (None, _) => "—".into(),
        };
        let filter = self
            .cell_box(
                ("visual-filter", ix),
                at(Cell::Filter),
                wrong(&|_| true, Spot::FieldFilter(ix)),
                editable,
                cx,
            )
            .accessibility_label(SharedString::from(t!(
                "visual.result.filter_of",
                name = label
            )))
            .aria_value(filter_value)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.pick_cell(ix, Cell::Filter, cx);
                this.open_condition(Subject::RowFilter(ix), window, cx);
            }))
            .map(|cell| match filter_text {
                Some(text) => cell
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(code_font(cx))
                            .child(text),
                    )
                    .when(after_group, |cell| {
                        cell.child(self.chip(t!("visual.result.after_group").into(), cx))
                    }),
                None => cell,
            });
        let cell = |width: f32, content: AnyElement| {
            div()
                .flex_none()
                .w(self.z(width))
                .px(self.z(4.))
                .child(content)
        };
        h_flex()
            .id(("visual-row", ix))
            .test_support()
            .aria_label(label.clone())
            .aria_selected(picked)
            .w_full()
            .h(self.z(board::RESULT_ROW))
            .border_b_1()
            .border_color(color(tokens.grid))
            .when(picked, |row| row.bg(color(tokens.sel_strong)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.press(Grab::Row(ix), event.position, window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(
                h_flex().flex_none().w(self.z(GRIP)).justify_center().child(
                    Icon::new(IconName::GripVertical)
                        .size(self.z(12.))
                        .text_color(color(tokens.fg2)),
                ),
            )
            .child(
                BaseButton::new(("visual-show", ix))
                    .focusable(false)
                    .accessibility_label(SharedString::from(t!(
                        "visual.result.show_field",
                        name = label
                    )))
                    .aria_toggled(ui::toggle::toggled(show))
                    .disabled(!editable)
                    .flex_none()
                    .w(self.z(SHOW))
                    .h_full()
                    .justify_start()
                    .pl(self.z(8.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.toggle_show(ix, window, cx)),
                    )
                    .child(self.check(show, tokens)),
            )
            .child(
                h_flex()
                    .id(("visual-row-text", ix))
                    .test_support()
                    .aria_label(label.clone())
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px(self.z(8.))
                    .gap(self.z(5.))
                    .font_family(code_font(cx))
                    .text_size(self.z(11.5))
                    .text_color(color(ink))
                    .when(computed, |text| {
                        text.cursor_text()
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_computed(Some(ix), window, cx)
                            }))
                            .child(
                                Icon::new(IconName::SquareFunction)
                                    .size(self.z(12.))
                                    .text_color(color(tokens.fg2)),
                            )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .when(gone, |name| name.line_through())
                            .child(label.clone()),
                    ),
            )
            .child(cell(NAME, name))
            .child(cell(SORT, sort.into_any_element()))
            .child(cell(GROUP, group.into_any_element()))
            .child(cell(FILTER, filter.into_any_element()))
            .child(
                h_flex()
                    .flex_none()
                    .w(self.z(REMOVE))
                    .justify_center()
                    .child(self.cross(
                        format!("visual-row-remove-{ix}"),
                        t!("visual.remove", name = label).into(),
                        editable,
                        cx.listener(move |this, _, window, cx| this.remove_row(ix, window, cx)),
                        cx,
                    )),
            )
            .into_any_element()
    }

    /// The kind of the column a Count if tests.
    fn count_if_kind(&self, ix: usize) -> ValueKind {
        let query = &self.board.query;
        match (query.fields.get(ix).map(|field| &field.value), &self.target) {
            (Some(FieldValue::Column(column)), Some(target)) => {
                words::kind_of(query, column, target.dialect)
            }
            _ => ValueKind::Unknown,
        }
    }

    /// What shows under a row: what to fix in red, or that its total counts rows more than once in
    /// yellow.
    fn result_note(&self, ix: usize, note: &board::Note, cx: &App) -> AnyElement {
        let tokens = tokens(cx);
        let (lines, ink, id): (Vec<SharedString>, _, &'static str) = match note {
            board::Note::Problem(problem) => (
                self.target
                    .as_ref()
                    .map(|target| words::note(&self.board.query, problem, target))
                    .into_iter()
                    .collect(),
                tokens.err,
                "visual-row-problem",
            ),
            board::Note::Warning(warning) => (
                words::warning_note(&self.board.query, warning).to_vec(),
                tokens.warn,
                "visual-row-warning",
            ),
        };
        let warning = matches!(note, board::Note::Warning(_));
        div()
            .id((id, ix))
            .test_support()
            .aria_label(SharedString::from(lines.join(" ")))
            .w_full()
            .h(self.z(note.height()))
            .pl(self.z(GRIP + 8.))
            .pr(self.z(8.))
            .pt(self.z(2.))
            .overflow_hidden()
            .text_size(self.z(11.5))
            .line_height(self.z(16.))
            .text_color(color(ink))
            .when(warning, |line| {
                line.border_b_1().border_color(color(tokens.grid))
            })
            .children(lines.into_iter().map(|line| div().truncate().child(line)))
            .into_any_element()
    }

    // ---- The Filter box ----

    fn filter_box(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let lines = self.filter_lines();
        let title: SharedString = t!("visual.filter_box.title").into();
        let sub: SharedString = t!("visual.filter_box.sub").into();
        let content: Vec<AnyElement> = lines
            .iter()
            .enumerate()
            .map(|(at, line)| self.filter_line(at, line, cx))
            .collect();
        self.put(self.filter_area())
            .id("visual-filter-box")
            .test_support()
            .aria_label(format!("{title}, {sub}"))
            .block_mouse_except_scroll()
            .bg(color(tokens.bg))
            .border_1()
            .border_color(color(tokens.edge))
            .text_size(self.z(12.))
            .child(
                h_flex()
                    .h(self.z(board::FILTER_HEAD))
                    .w_full()
                    .px(self.z(8.))
                    .gap(self.z(6.))
                    .bg(color(tokens.panel))
                    .border_b_1()
                    .border_color(color(tokens.line))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            let place = this.board.filter;
                            this.press(Grab::Filter(place), event.position, window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        Icon::new(IconName::Funnel)
                            .size(self.z(12.))
                            .text_color(color(tokens.fg2)),
                    )
                    .child(
                        div()
                            .text_size(self.z(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(div().text_color(color(tokens.fg2)).child(sub)),
            )
            .children(content)
            .into_any_element()
    }

    fn filter_line(&self, at: usize, line: &FilterLine, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let query = &self.board.query;
        let editable = self.can_edit();
        let indent = |depth: usize| self.z(8. + depth as f32 * board::FILTER_INDENT);
        let row = |depth: usize| {
            h_flex()
                .w_full()
                .h(self.z(board::FILTER_ROW))
                .pl(indent(depth))
                .pr(self.z(8.))
                .gap(self.z(6.))
        };
        // `visual-filter-add-condition` for the box's own group, `…-condition-1-0` inside it.
        let id_of = |name: &str, path: &[usize]| {
            let mut id = format!("visual-filter-{name}");
            for step in path {
                id.push_str(&format!("-{step}"));
            }
            SharedString::from(id)
        };
        match line {
            FilterLine::Group { path, depth } => {
                let any = match path.as_slice() {
                    [] => query.filter.any,
                    _ => match board::condition_at(&query.filter, path) {
                        Some(Condition::Group(group)) => group.any,
                        _ => false,
                    },
                };
                let text: SharedString = if any {
                    t!("visual.filter_box.any_of").into()
                } else {
                    t!("visual.filter_box.all_of").into()
                };
                let of = MenuFor::Any(path.clone());
                let open = self.menu_open() == Some(&of);
                let menu_path = path.clone();
                let picker = div()
                    .relative()
                    .child(ui::button::closes_by_press(
                        self.cell_box(id_of("any", path), open, false, editable, cx)
                            .w_auto()
                            .accessibility_label(SharedString::from(t!("visual.join.and_or")))
                            .aria_value(text.clone())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_menu(MenuFor::Any(menu_path.clone()), window, cx)
                            }))
                            .child(text)
                            .child(self.opens(cx)),
                        open,
                        ui::listen(cx, |this: &mut Self, window, cx| {
                            this.close_menu(window, cx)
                        }),
                    ))
                    .children(self.cell_menu(&of, cx));
                let remove = (!path.is_empty()).then(|| {
                    let path = path.clone();
                    self.cross(
                        id_of("remove", &path).to_string(),
                        t!("visual.filter_box.remove_group").into(),
                        editable,
                        cx.listener(move |this, _, window, cx| {
                            this.remove_filter_item(&path, window, cx)
                        }),
                        cx,
                    )
                });
                row(*depth)
                    .id(("visual-filter-line", at))
                    .child(picker)
                    .child(div().flex_1())
                    .children(remove)
                    .into_any_element()
            }
            FilterLine::Condition { path, depth } => {
                let Some(item) = board::condition_at(&query.filter, path) else {
                    return div().into_any_element();
                };
                // A Has rows in is wrong too when its own query is.
                let wrong = self
                    .problems
                    .iter()
                    .any(|problem| match problem.at.path.first() {
                        None => matches!(&problem.at.spot, Spot::Condition(on)
                            if on.owner == Owner::Filter && on.path == *path),
                        Some(Step::Exists(on)) => on.owner == Owner::Filter && on.path == *path,
                        Some(Step::Subquery(_)) => false,
                    });
                let text: SharedString = self
                    .target
                    .as_ref()
                    .map(|target| words::condition_text(query, item, target.dialect))
                    .unwrap_or_default()
                    .into();
                let edits = matches!(
                    item,
                    Condition::Test { .. } | Condition::Custom(_) | Condition::Exists { .. }
                );
                let open_path = path.clone();
                let parts: Vec<AnyElement> = match item {
                    Condition::Test { column, test } => {
                        let kind = self.target.as_ref().map_or(ValueKind::Unknown, |target| {
                            words::kind_of(query, column, target.dialect)
                        });
                        self.test_parts(query, column, test, kind, cx)
                    }
                    Condition::Exists {
                        negated,
                        query: inner,
                    } => {
                        let dialect = self.dialect();
                        let (head, name, on) = words::exists_parts(query, inner, *negated, dialect);
                        let mut parts = vec![
                            h_flex()
                                .flex_none()
                                .h(self.z(18.))
                                .px(self.z(5.))
                                .gap(self.z(4.))
                                .border_1()
                                .border_color(color(tokens.line))
                                .child(head)
                                .child(self.opens(cx))
                                .into_any_element(),
                            div()
                                .flex_none()
                                .font_family(code_font(cx))
                                .child(name)
                                .into_any_element(),
                        ];
                        if let Some(on) = on {
                            parts.push(
                                div()
                                    .flex_none()
                                    .text_color(color(tokens.fg2))
                                    .child(t!("visual.exists.where").to_string())
                                    .into_any_element(),
                            );
                            parts.push(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(code_font(cx))
                                    .child(on)
                                    .into_any_element(),
                            );
                        }
                        parts
                    }
                    Condition::Custom(_) => vec![
                        Icon::new(IconName::SquareCode)
                            .size(self.z(12.))
                            .text_color(color(tokens.fg2))
                            .into_any_element(),
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(code_font(cx))
                            .child(text.clone())
                            .into_any_element(),
                    ],
                    _ => vec![
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(code_font(cx))
                            .child(text.clone())
                            .into_any_element(),
                    ],
                };
                let remove_path = path.clone();
                row(*depth)
                    .id(("visual-filter-line", at))
                    .child(
                        h_flex()
                            .id(id_of("condition", path))
                            .test_support()
                            .aria_label(text)
                            .flex_1()
                            .min_w_0()
                            .h(self.z(22.))
                            .gap(self.z(6.))
                            .px(self.z(4.))
                            .border_1()
                            .border_color(color(if wrong { tokens.err } else { tokens.bg }))
                            .text_size(self.z(11.5))
                            .when(edits && editable, |line| {
                                line.cursor_pointer()
                                    .hover(|style| style.bg(color(tokens.hover)))
                                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_condition(
                                            Subject::Filter(open_path.clone()),
                                            window,
                                            cx,
                                        )
                                    }))
                            })
                            .children(parts),
                    )
                    .child(self.cross(
                        id_of("remove", path).to_string(),
                        t!("visual.join.remove_condition").into(),
                        editable,
                        cx.listener(move |this, _, window, cx| {
                            this.remove_filter_item(&remove_path, window, cx)
                        }),
                        cx,
                    ))
                    .into_any_element()
            }
            FilterLine::Add { path, depth } => {
                let open = self
                    .choosing
                    .as_ref()
                    .filter(|choosing| choosing.path == *path)
                    .map(|choosing| choosing.chooser.clone());
                let button = |id: SharedString, label: SharedString| {
                    BaseButton::new(id)
                        .focusable(false)
                        .accessibility_label(label.clone())
                        .disabled(!editable)
                        .h(self.z(22.))
                        .px(self.z(4.))
                        .gap(self.z(4.))
                        .text_color(color(tokens.fg2))
                        .hover(|style| style.text_color(color(tokens.fg)))
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .child(Icon::new(IconName::Plus).size(self.z(12.)))
                        .child(label)
                };
                let (add_path, group_path) = (path.clone(), path.clone());
                let add_condition = ui::button::closes_by_press(
                    button(
                        id_of("add-condition", path),
                        t!("visual.join.add_condition").into(),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_condition(add_path.clone(), window, cx)
                    })),
                    open.is_some(),
                    ui::listen(cx, |this: &mut Self, window, cx| {
                        this.close_choosing(window, cx)
                    }),
                );
                row(*depth)
                    .id(("visual-filter-line", at))
                    .child(
                        div()
                            .relative()
                            .child(add_condition)
                            .children(open.map(|chooser| ui::menu::below(chooser, false))),
                    )
                    .child(
                        button(
                            id_of("add-group", path),
                            t!("visual.filter_box.add_group").into(),
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.add_group(&group_path, window, cx),
                        )),
                    )
                    .into_any_element()
            }
            FilterLine::Problem { path, depth } => {
                let text = self
                    .problems
                    .iter()
                    .find(|problem| {
                        problem.at.path.is_empty()
                            && matches!(&problem.at.spot, Spot::Condition(on)
                                if on.owner == Owner::Filter && on.path == *path)
                    })
                    .zip(self.target.as_ref())
                    .map(|(problem, target)| words::note(query, problem, target))
                    .unwrap_or_default();
                div()
                    .id(id_of("problem", path))
                    .test_support()
                    .aria_label(text.clone())
                    .w_full()
                    .h(self.z(board::RESULT_MESSAGE))
                    .pl(indent(*depth) + self.z(4.))
                    .pr(self.z(8.))
                    .truncate()
                    .text_size(self.z(11.5))
                    .text_color(color(tokens.err))
                    .child(text)
                    .into_any_element()
            }
        }
    }

    /// A test of the Filter box on one line: the column, the sign in a box, the values in a box or
    /// as chips.
    fn test_parts(
        &self,
        query: &Query,
        column: &ColumnRef,
        test: &Test,
        kind: ValueKind,
        cx: &App,
    ) -> Vec<AnyElement> {
        let tokens = tokens(cx);
        let boxed = |text: String| {
            div()
                .flex_none()
                .h(self.z(18.))
                .px(self.z(5.))
                .flex()
                .items_center()
                .border_1()
                .border_color(color(tokens.line))
                .font_family(code_font(cx))
                .child(text)
                .into_any_element()
        };
        let operand = |operand: &Operand| match operand {
            Operand::Column(of) => words::column(query, of),
            Operand::Value(text) => words::shown_value(text, kind),
        };
        let mut parts = vec![
            div()
                .flex_none()
                .font_family(code_font(cx))
                .child(words::column(query, column))
                .into_any_element(),
            boxed(words::Sign::of(test).text().to_owned()),
        ];
        match test {
            Test::Compare { right, .. } => parts.push(boxed(operand(right))),
            Test::Between { low, high } => {
                parts.push(boxed(operand(low)));
                parts.push(
                    div()
                        .child(t!("visual.join.and").to_string())
                        .into_any_element(),
                );
                parts.push(boxed(operand(high)));
            }
            Test::In { values, .. } => parts.extend(
                values
                    .iter()
                    .map(|value| boxed(words::shown_value(value, kind))),
            ),
            Test::Null { .. } => {}
        }
        parts
    }

    // ---- Over the boxes ----

    /// The line from the column dragged to the pointer, and its name beside it.
    fn pulled(&self, cx: &App) -> Vec<AnyElement> {
        let Some(drag) = self.drag.as_ref().filter(|drag| drag.moved) else {
            return Vec::new();
        };
        let tokens = tokens(cx);
        let query = &self.board.query;
        let at = drag.at - self.area.get().origin;
        let pointer = pos(at.x.into(), at.y.into());
        let (from, name) = match &drag.grab {
            Grab::Column(column) => (self.side_of(column), words::column(query, column)),
            Grab::Line {
                join,
                condition,
                end,
                column,
            } => {
                let other = self
                    .wires
                    .iter()
                    .find(|wire| wire.join == *join)
                    .and_then(|wire| {
                        wire.curves
                            .iter()
                            .find(|curve| curve.condition == *condition)
                    })
                    .map(|curve| match end {
                        End::From => curve.to,
                        End::To => curve.from,
                    });
                (other, words::column(query, column))
            }
            Grab::Row(ix) => (None, words::field_label(query, *ix)),
            _ => return Vec::new(),
        };
        let mut drawn = Vec::new();
        if let Some(from) = from {
            let ink = color(tokens.accent);
            let from = self.view.to_screen(from);
            drawn.push(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let at = |pos: Pos| bounds.origin + point(px(pos.x), px(pos.y));
                        let mut path = PathBuilder::stroke(px(1.5)).dash_array(&[px(5.), px(4.)]);
                        path.move_to(at(from));
                        path.line_to(at(pointer));
                        if let Ok(path) = path.build() {
                            window.paint_path(path, ink);
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .into_any_element(),
            );
        }
        drawn.push(
            div()
                .id("visual-drag")
                .test_support()
                .aria_label(name.clone())
                .absolute()
                .left(px(pointer.x + 12.))
                .top(px(pointer.y + 12.))
                .px(px(8.))
                .py(px(3.))
                .bg(color(tokens.bg))
                .border_1()
                .border_color(color(tokens.line))
                .font_family(code_font(cx))
                .text_size(px(TEXT_SM))
                .whitespace_nowrap()
                .child(name)
                .into_any_element(),
        );
        drawn
    }

    /// Where a line from `column` leaves its box: the side nearer the pointer.
    fn side_of(&self, column: &ColumnRef) -> Option<Pos> {
        let frame = self.frames.iter().find(|frame| frame.id == column.source)?;
        let table = self.table(column.source)?;
        let at = self.canvas_at(self.drag.as_ref()?.at);
        let middle = frame.area.x + frame.area.w / 2.;
        let x = if at.x < middle {
            frame.area.x
        } else {
            frame.area.right()
        };
        Some(pos(x, frame.row_y(&column.column, &table)))
    }

    /// Over the whole canvas while a table of the tree is dragged, so it can drop on a box too.
    fn landing(&self, cx: &mut Context<Self>) -> AnyElement {
        let edge = color(tokens(cx).accent);
        div()
            .id("visual-landing")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .drag_over::<RowDrag>(move |style, _, _, _| style.border_2().border_color(edge))
            .on_drop(cx.listener(|this, drag: &RowDrag, window, cx| {
                this.receiving = false;
                if let Some(table) = &drag.table {
                    let name = Name::new(&*table.namespace, &*table.relation);
                    this.drop_table(name, window.mouse_position(), window, cx);
                }
            }))
            .into_any_element()
    }

    fn zoom_control(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let hover = color(tokens.hover);
        let percent: SharedString = format!("{:.0}%", self.view.zoom * 100.).into();
        let part = |id: &'static str, label: SharedString, last: bool| {
            BaseButton::new(id)
                .focusable(false)
                .accessibility_label(label)
                .h(px(HIT))
                .min_w(px(26.))
                .px(px(6.))
                .when(!last, |part| {
                    part.border_r_1().border_color(color(tokens.line))
                })
                .hover(move |style| style.bg(hover))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
        };
        h_flex()
            .absolute()
            .right(px(16.))
            .bottom(px(14.))
            .occlude()
            .border_1()
            .border_color(color(tokens.line))
            .bg(color(tokens.bg))
            .text_size(px(TEXT_SM))
            .child(
                part("visual-zoom-out", t!("visual.zoom_out").into(), false)
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_to(this.view.step(false), cx)))
                    .child(Icon::new(IconName::Minus).size(px(ICON_SM))),
            )
            .child(
                part("visual-zoom", t!("visual.zoom_actual").into(), false)
                    .aria_value(percent.clone())
                    .min_w(px(48.))
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_to(1., cx)))
                    .child(percent),
            )
            .child(
                part("visual-zoom-in", t!("visual.zoom_in").into(), false)
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_to(this.view.step(true), cx)))
                    .child(Icon::new(IconName::Plus).size(px(ICON_SM))),
            )
            .child(
                part("visual-fit", t!("visual.fit").into(), true)
                    .on_click(cx.listener(|this, _, _, cx| this.fit(cx)))
                    .child(t!("visual.fit").to_string()),
            )
            .into_any_element()
    }

    /// What a condition box edits: a cell of a row, a line of the Filter box.
    pub(super) fn condition_area(&self, subject: &Subject) -> Option<Area> {
        match subject {
            Subject::Join(_) => None,
            Subject::RowFilter(ix) | Subject::CountIf(ix) => {
                let right = board::RESULT_WIDTH - REMOVE - FILTER;
                let (x, w) = match subject {
                    Subject::RowFilter(_) => (right, FILTER),
                    _ => (right - GROUP, GROUP),
                };
                Some(Area {
                    x: self.board.result.x + x,
                    y: self.row_y(*ix),
                    w,
                    h: board::RESULT_ROW,
                })
            }
            Subject::Filter(path) => {
                let lines = self.filter_lines();
                let line = lines.iter().position(
                    |line| matches!(line, FilterLine::Condition { path: at, .. } if at == path),
                )?;
                let x = 8. + path.len() as f32 * board::FILTER_INDENT;
                Some(Area {
                    x: self.board.filter.x + x,
                    y: self.board.filter.y + board::filter_line_top(&lines, line),
                    w: board::FILTER_WIDTH - x,
                    h: board::FILTER_ROW,
                })
            }
        }
    }

    /// The join editor under the label of its line; a condition box under what it edits: a
    /// cell of a row, a line of the Filter box. Inside the window.
    fn join_popup(&self, cx: &App) -> Option<AnyElement> {
        let (join_box, _) = self.join_box.as_ref()?;
        let half = super::join_box::WIDTH / 2.;
        let at = match join_box.read(cx).subject() {
            Subject::Join(id) => {
                let label = self
                    .wires
                    .iter()
                    .find(|wire| wire.join == *id)
                    .map_or_else(Pos::default, |wire| self.view.to_screen(wire.label));
                pos(label.x - half, label.y + 14. * self.view.zoom)
            }
            subject => {
                let cell = self.condition_area(subject)?;
                self.view.to_screen(pos(cell.x, cell.bottom()))
            }
        };
        Some(
            deferred(
                anchored()
                    .position(self.area.get().origin + point(px(at.x), px(at.y)))
                    .snap_to_window_with_margin(px(8.))
                    .child(join_box.clone()),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// Computed Column under Add Computed Column, or under the row it changes.
    fn computed_popup(&self, cx: &App) -> Option<AnyElement> {
        let (computed, _) = self.computed.as_ref()?;
        let result = self.result_area();
        let y = match computed.read(cx).row() {
            Some(ix) => self.row_y(ix) + board::RESULT_ROW,
            None => result.bottom(),
        };
        let at = self.view.to_screen(pos(result.x + GRIP + SHOW, y));
        Some(
            deferred(
                anchored()
                    .position(self.area.get().origin + point(px(at.x), px(at.y + 2.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(computed.clone()),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn area(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let over = self
            .drag
            .as_ref()
            .filter(|drag| drag.moved)
            .and_then(|drag| self.over(drag.at).filter(|over| self.lands(drag, over)));
        let (column, gap) = match &over {
            Some(Over::Column(column)) => (Some(column), None),
            Some(Over::Gap(gap)) => (None, Some(*gap)),
            None => (None, None),
        };
        let moving = self
            .drag
            .as_ref()
            .is_some_and(|drag| drag.moved && matches!(drag.grab, Grab::Canvas(_)));
        let boxes: Vec<AnyElement> = self
            .stacked()
            .filter(|frame| self.in_sight(frame.area))
            .map(|frame| self.table_box(frame, column, cx))
            .collect();
        div()
            .id("visual-canvas")
            .test_support()
            .aria_label(SharedString::from(t!("visual.visual")))
            .track_focus(&self.focus)
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .bg(color(tokens.bg))
            .text_color(color(tokens.fg))
            .when(moving, |area| area.cursor_grabbing())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.press_canvas(event.position, window, cx)
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.drag.is_some() {
                    return;
                }
                let line = this.line_at(this.canvas_at(event.position));
                let line = line.map(|(join, _)| join);
                if line != this.over_line {
                    this.over_line = line;
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered && this.over_line.take().is_some() {
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                this.scrolled(event, window, cx);
                cx.stop_propagation();
            }))
            .on_pinch(cx.listener(|this, event: &PinchEvent, _, cx| {
                this.pinched(event, cx);
                cx.stop_propagation();
            }))
            .child(self.back(cx))
            .children(self.labels(cx))
            .child(self.result_box(gap, cx))
            .child(self.filter_box(cx))
            .children(boxes)
            .children(self.pulled(cx))
            .child(self.zoom_control(cx))
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<RowDrag>, _, cx| {
                let table = event.drag(cx).table.as_ref();
                let takes =
                    table.is_some_and(|table| this.takes_tables_of() == Some(table.connection));
                if takes != this.receiving {
                    this.receiving = takes;
                    cx.notify();
                }
            }))
            .when(self.receiving && cx.has_active_drag(), |area| {
                area.child(self.landing(cx))
            })
            .children(self.join_popup(cx))
            .children(self.computed_popup(cx))
            .into_any_element()
    }

    // ---- The SQL pane ----

    fn sql_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let title: SharedString = t!("visual.sql.title").into();
        let body = match &self.sql {
            Some(_) => div()
                .flex_1()
                .min_h_0()
                .child(
                    Editor::new(&self.sql_editor)
                        .appearance(false)
                        .readonly(true)
                        .h_full()
                        .font_family(theme::code_font(cx))
                        .text_size(px(code_text(cx)))
                        .line_height(px(editor_line(cx))),
                )
                .into_any_element(),
            None => self.fix_list(cx),
        };
        v_flex()
            .id("visual-sql")
            .test_support()
            .aria_label(title.clone())
            .flex_none()
            .w(px(self.sql_width))
            .h_full()
            .bg(color(tokens.bg))
            .child(
                h_flex()
                    .flex_none()
                    .h(px(30.))
                    .pl(px(10.))
                    .pr(px(4.))
                    .gap(px(6.))
                    .bg(color(tokens.panel))
                    .border_b_1()
                    .border_color(color(tokens.line))
                    .child(
                        Icon::new(IconName::Code)
                            .size(px(ICON_SM))
                            .flex_none()
                            .text_color(color(tokens.fg2)),
                    )
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(
                        div()
                            .text_size(px(TEXT_SM))
                            .text_color(color(tokens.fg2))
                            .child(t!("visual.sql.read_only").to_string()),
                    )
                    .child(div().flex_1())
                    .child(ui::button::off(
                        ui::button::small_button(
                            "visual-copy-sql",
                            Some(IconName::Copy),
                            t!("visual.sql.copy"),
                            ui::button::Look::Plain,
                            tokens.panel,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.copy_sql(cx))),
                        self.sql.is_none(),
                    ))
                    .child(
                        ui::button::icon_button(
                            "visual-close-sql",
                            IconName::X,
                            ICON_SM,
                            t!("visual.sql.close"),
                        )
                        .ghost()
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_sql(window, cx))),
                    ),
            )
            .child(body)
            .into_any_element()
    }

    /// What has to be fixed before there is a statement.
    fn fix_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let fixes = self.fixes();
        let title: SharedString = match fixes.len() {
            1 => t!("visual.sql.fix_one").into(),
            count => t!("visual.sql.fix_many", count = count).into(),
        };
        let hover = color(tokens.hover);
        let rows = fixes.into_iter().enumerate().map(|(ix, marked)| {
            let (text, bold) = safety::bold(&marked);
            let text: SharedString = text.into();
            let bold = bold.into_iter().map(|range| {
                let style = HighlightStyle {
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..Default::default()
                };
                (range, style)
            });
            let on = self.fix == Some(ix);
            h_flex()
                .id(("visual-fix", ix))
                .test_support()
                .aria_label(text.clone())
                .aria_selected(on)
                .items_start()
                .w_full()
                .gap(px(8.))
                .px(px(12.))
                .py(px(6.))
                .border_t_1()
                .border_color(color(tokens.grid))
                .cursor_pointer()
                .when(on, |row| row.bg(color(tokens.sel_strong)))
                .when(!on, |row| row.hover(move |style| style.bg(hover)))
                .on_click(cx.listener(move |this, _, window, cx| this.go_to(ix, window, cx)))
                .child(
                    Icon::new(IconName::CircleAlert)
                        .size(px(ICON_SM))
                        .mt(px(2.))
                        .flex_none()
                        .text_color(color(tokens.err)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(StyledText::new(text).with_highlights(bold)),
                )
        });
        v_flex()
            .id("visual-fixes")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .text_size(px(TEXT))
            .line_height(relative(1.45))
            .child(
                div()
                    .id("visual-fixes-title")
                    .test_support()
                    .aria_label(title.clone())
                    .px(px(12.))
                    .pt(px(10.))
                    .pb(px(6.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .children(rows)
            .into_any_element()
    }

    /// The canvas, and the SQL pane beside it.
    fn panes(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.weak_entity();
        let room = f32::from(self.area.get().size.width);
        let dragging = self.splitting.is_some() && cx.has_active_drag();
        h_flex()
            .relative()
            .flex_1()
            .min_h_0()
            .items_stretch()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .children(self.crumbs(cx))
                    .child(self.area(cx)),
            )
            .when(self.sql_open, |row| {
                row.child(ui::splitter::line(cx))
                    .child(self.sql_pane(cx))
                    .child(ui::splitter::grab(
                        "visual-splitter",
                        px(room),
                        dragging,
                        move |at, _, cx| {
                            let _ = this.update(cx, |this, _| {
                                this.splitting = Some((at, this.sql_width));
                            });
                        },
                        cx,
                    ))
                    .on_drag_move(cx.listener(
                        |this, event: &DragMoveEvent<ui::splitter::Drag>, _, cx| {
                            let Some((from, width)) = this.splitting else {
                                return;
                            };
                            let whole = f32::from(this.area.get().size.width) + this.sql_width;
                            let width = width + f32::from(from - event.event.position.x);
                            let width = width.min(whole * 0.7).max(SQL_LEAST);
                            if width != this.sql_width {
                                this.sql_width = width;
                                cx.notify();
                            }
                        },
                    ))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.end_split(cx)),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.end_split(cx)),
                    )
            })
            .into_any_element()
    }

    /// Over a subquery's canvas: Back, the way down to it, how deep it is.
    fn crumbs(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.above.is_empty() {
            return None;
        }
        let tokens = tokens(cx);
        let hover = color(tokens.hover);
        let mut names: Vec<SharedString> = vec![self.relation.clone().into()];
        names.extend(self.above.iter().map(|above| {
            let alias = above.board.query.source(above.into);
            SharedString::from(alias.map_or("?", |source| source.alias.as_str()).to_owned())
        }));
        let last = names.len() - 1;
        let mut parts: Vec<AnyElement> = Vec::new();
        for (at, name) in names.into_iter().enumerate() {
            if at > 0 {
                parts.push(
                    Icon::new(IconName::ChevronRight)
                        .size(px(ICON_SM))
                        .flex_none()
                        .text_color(color(tokens.fg2))
                        .into_any_element(),
                );
            }
            if at == last {
                parts.push(
                    div()
                        .id("visual-crumb-here")
                        .test_support()
                        .aria_label(name.clone())
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(name)
                        .into_any_element(),
                );
                continue;
            }
            parts.push(
                BaseButton::new(("visual-crumb", at))
                    .focusable(false)
                    .accessibility_label(name.clone())
                    .flex_none()
                    .h(px(22.))
                    .px(px(4.))
                    .text_color(color(tokens.fg2))
                    .hover(move |style| style.bg(hover))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(move |this, _, window, cx| this.go_up(at, window, cx)))
                    .child(name)
                    .into_any_element(),
            );
        }
        let level: SharedString = t!(
            "visual.level",
            level = self.level(),
            most = qd_sql::visual::MAX_DEPTH
        )
        .into();
        let back = ui::button::keeps_focus(ui::button::small_button(
            "visual-back",
            Some(IconName::ArrowLeft),
            t!("visual.back"),
            ui::button::Look::Plain,
            tokens.panel,
            cx,
        ))
        .on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx)));
        let tip =
            ui::tooltip::Tooltip::new(("visual-back", 1usize), t!("visual.back").into_owned())
                .keys("cmd-[");
        Some(
            h_flex()
                .id("visual-crumbs")
                .test_support()
                .flex_none()
                .h(px(HIT + 8.))
                .px(px(8.))
                .gap(px(6.))
                .bg(color(tokens.panel))
                .border_b_1()
                .border_color(color(tokens.line))
                .text_size(px(TEXT))
                .child(ui::tooltip::around(("visual-back", 2usize), back, tip))
                .children(parts)
                .child(
                    div()
                        .id("visual-level")
                        .test_support()
                        .aria_label(level.clone())
                        .flex_none()
                        .ml(px(4.))
                        .px(px(4.))
                        .border_1()
                        .border_color(color(tokens.line))
                        .text_size(px(TEXT_SM))
                        .text_color(color(tokens.fg2))
                        .child(level),
                )
                .into_any_element(),
        )
    }

    fn end_split(&mut self, cx: &mut Context<Self>) {
        if self.splitting.take().is_some() {
            cx.notify();
        }
    }

    // ---- Around them ----

    fn notices(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let name = || {
            self.saved
                .as_ref()
                .map(|saved| saved.name.clone())
                .unwrap_or_default()
        };
        let behind = tokens(cx).panel;
        let mut notices = Vec::new();
        match self.stale {
            Some(Stale::Changed) => {
                let again = ui::button::small_button(
                    "visual-read-again",
                    None,
                    t!("visual.read_again"),
                    ui::button::Look::Plain,
                    behind,
                    cx,
                )
                .on_click(cx.listener(|_, _, _, cx| cx.emit(VisualEvent::ReadAgain)));
                notices.push(ui::message::with_fix(
                    "visual-stale",
                    Tone::Info,
                    None,
                    t!("visual.changed").into(),
                    None,
                    Some(again.into_any_element()),
                    cx,
                ));
            }
            Some(Stale::Deleted) => notices.push(ui::message::plain(
                "visual-stale",
                Tone::Warn,
                t!("table.deleted", name = name()).into(),
                cx,
            )),
            None => {}
        }
        if let Some(trouble) = self.trouble.as_ref().filter(|_| self.is_ready()) {
            notices.push(ui::message::rich(
                "visual-trouble",
                Tone::Warn,
                None,
                &trouble.text(&name()),
                cx,
            ));
        }
        if let Some(drifted) = self.drifted.as_ref().filter(|_| self.is_ready()) {
            notices.push(ui::message::rich(
                "visual-drift",
                Tone::Err,
                None,
                drifted,
                cx,
            ));
        }
        if let Some(failed) = &self.failed {
            let dismiss = ui::button::small_button(
                "visual-dismiss",
                None,
                t!("visual.dismiss"),
                ui::button::Look::Plain,
                behind,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.failed = None;
                cx.notify();
            }));
            notices.push(ui::message::with_fix(
                "visual-failure",
                Tone::Err,
                None,
                failed.clone(),
                None,
                Some(dismiss.into_any_element()),
                cx,
            ));
        }
        let line = color(tokens(cx).line);
        notices
            .into_iter()
            .map(|notice| {
                div()
                    .flex_none()
                    .bg(color(behind))
                    .border_b_1()
                    .border_color(line)
                    .child(notice)
                    .into_any_element()
            })
            .collect()
    }

    /// In place of the canvas when there is none to draw.
    fn instead(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let behind = tokens(cx).bg;
        let table = &self.relation;
        let retry = |cx: &mut Context<Self>| {
            ui::button::regular(
                "visual-retry",
                Some(IconName::RefreshCw),
                t!("visual.retry"),
                ui::button::Look::Plain,
                behind,
                cx,
            )
            .on_click(cx.listener(|_, _, _, cx| cx.emit(VisualEvent::ReadAgain)))
        };
        Some(match &self.state {
            State::Ready => return None,
            State::NotAsked => div().flex_1().into_any_element(),
            State::Loading(since) if since.elapsed() < SPIN_AFTER => {
                div().flex_1().into_any_element()
            }
            State::Loading(_) => {
                ui::empty::waiting("visual-reading", t!("visual.reading", table = table), cx)
                    .into_any_element()
            }
            State::Failed(reason) => {
                let text = t!("visual.failed", reason = reason);
                ui::empty::empty("visual-failed", text, None, cx)
                    .child(retry(cx))
                    .into_any_element()
            }
            State::Gone => {
                let text = t!("visual.gone", table = table);
                ui::empty::empty("visual-gone", text, None, cx)
                    .child(retry(cx))
                    .into_any_element()
            }
        })
    }

    /// Keys of the canvas, not of a field or the join editor in it.
    fn own_key(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>),
    ) {
        if self.focus.is_focused(window) {
            run(self, window, cx);
        } else {
            cx.propagate();
        }
    }
}

/// Every 16 px of the canvas, or further apart when the zoom brings them too near.
fn paint_dots(bounds: Bounds<Pixels>, view: board::View, ink: Hsla, window: &mut Window) {
    let mut step = DOTS * view.zoom;
    while step < DOTS_APART {
        step *= 2.;
    }
    let first = |scroll: f32| (-scroll * view.zoom).rem_euclid(step);
    let (width, height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let mut y = first(view.scroll.y);
    while y < height {
        let mut x = first(view.scroll.x);
        while x < width {
            let at = bounds.origin + point(px(x.round()), px(y.round()));
            window.paint_quad(fill(Bounds::new(at, size(px(1.), px(1.))), ink));
            x += step;
        }
        y += step;
    }
}

impl Render for Visual {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.instead(cx) {
            Some(instead) => instead,
            None => self.panes(cx),
        };
        v_flex()
            .id("visual")
            .test_support()
            .key_context(CONTEXT)
            .size_full()
            .text_size(px(TEXT))
            .on_action(cx.listener(|this, _: &Undo, window, cx| this.undo(window, cx)))
            .on_action(cx.listener(|this, _: &Redo, window, cx| this.redo(window, cx)))
            .on_action(
                cx.listener(|this, _: &ZoomCanvasIn, _, cx| this.zoom_to(this.view.step(true), cx)),
            )
            .on_action(
                cx.listener(|this, _: &ZoomCanvasOut, _, cx| {
                    this.zoom_to(this.view.step(false), cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ZoomCanvasActual, _, cx| this.zoom_to(1., cx)))
            .on_action(cx.listener(|this, _: &RemovePicked, window, cx| {
                this.own_key(window, cx, Self::remove_picked)
            }))
            .on_action(cx.listener(|this, _: &EditPicked, window, cx| {
                this.own_key(window, cx, Self::edit_picked)
            }))
            .on_action(cx.listener(|this, _: &LeavePicked, window, cx| {
                this.own_key(window, cx, Self::leave)
            }))
            .on_action(cx.listener(|this, _: &NextCell, window, cx| {
                this.own_key(window, cx, |this, _, cx| this.next_cell(true, cx))
            }))
            .on_action(cx.listener(|this, _: &PreviousCell, window, cx| {
                this.own_key(window, cx, |this, _, cx| this.next_cell(false, cx))
            }))
            .on_action(cx.listener(|this, _: &OuterCanvas, window, cx| {
                if this.level() == 0 {
                    return cx.propagate();
                }
                this.go_back(window, cx)
            }))
            .children(self.notices(cx))
            .child(body)
    }
}
