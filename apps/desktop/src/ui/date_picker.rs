//! The date and time picker: a field that takes ISO typed in, and a calendar under it from the
//! button at its end or ↓. The calendar works on a draft: a day picked, or the time row changed,
//! shows there; Done or `Enter` writes it into the field, `Esc` or a press outside drops it. A date
//! alone writes on the day picked. The value keeps its own time and offset: nothing is turned into
//! another time zone. Reading and writing the text is `date_text`.

use chrono::{Datelike, FixedOffset, NaiveDate, NaiveTime, Timelike};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{InputEvent, InputState, MoveDown};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rust_i18n::t;

use super::button::{Look, icon_button, off, small_button};
use super::tooltip::{Tooltip, around};
use super::{CALENDAR, Choose, Close, MENU, NextDay, NextWeek, PreviousDay, PreviousWeek, Size};
use crate::date_text::{self, Kind, Moment, Problem};
use crate::theme::{ICON_SM, TEXT, TEXT_SM, TEXT_XS, color, tokens};

/// 268 wide with 8 of padding; seven columns 2 apart fill what is left.
pub const CALENDAR_WIDTH: f32 = 268.;
const PADDING: f32 = 8.;
const GAP: f32 = 2.;
const DAY_HEIGHT: f32 = 28.;
const WEEKDAY_HEIGHT: f32 = 22.;
const TIME_FIELD_WIDTH: f32 = 40.;

pub enum DatePickerEvent {
    /// The text of the field changed, typed or written by the calendar.
    Change,
    /// `Enter` in the field, with the calendar closed: a filter applies.
    Enter,
}

pub struct DatePicker {
    id: SharedString,
    kind: Kind,
    size: Size,
    field: Entity<InputState>,
    /// What the line under the field says: set when the focus leaves the field or on `Enter`,
    /// followed while the text stays wrong, gone once it reads.
    problem: Option<Problem>,
    calendar: Option<Calendar>,
    /// Where the press that closed the calendar went down: on the calendar's button, the same
    /// press must not open it again.
    dismissed_at: Option<Point<Pixels>>,
    _subscriptions: Vec<Subscription>,
}

struct Calendar {
    /// The days take the keys.
    focus: FocusHandle,
    year: i32,
    month: u32,
    day: Option<NaiveDate>,
    /// Hour, minute, second.
    time: Option<[Entity<InputState>; 3]>,
    /// The time the calendar opened on: its fraction of a second stays while the row keeps its
    /// hour, minute and second.
    opened: NaiveTime,
    offset: Option<FixedOffset>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DatePickerEvent> for DatePicker {}

impl Focusable for DatePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl DatePicker {
    /// `id` names the elements: `{id}-input`, `{id}-calendar`, `{id}-day-2026-12-04`.
    pub fn new(
        id: impl Into<SharedString>,
        kind: Kind,
        size: Size,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = cx.new(|cx| InputState::new(window, cx));
        let subscription =
            cx.subscribe_in(&field, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    if this.problem.is_some() {
                        this.problem = this.value(cx).err();
                    }
                    cx.emit(DatePickerEvent::Change);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.check(window, cx);
                    cx.emit(DatePickerEvent::Enter);
                }
                InputEvent::Blur => this.check(window, cx),
                InputEvent::Focus => {}
            });
        Self {
            id: id.into(),
            kind,
            size,
            field,
            problem: None,
            calendar: None,
            dismissed_at: None,
            _subscriptions: vec![subscription],
        }
    }

    /// The calendar is open: a press on it is inside the view that holds the picker.
    pub fn calendar_open(&self) -> bool {
        self.calendar.is_some()
    }

    pub fn text(&self, cx: &App) -> SharedString {
        self.field.read(cx).value()
    }

    /// The value of the field, `None` when it is empty.
    pub fn value(&self, cx: &App) -> Result<Option<Moment>, Problem> {
        date_text::read(&self.text(cx), self.kind)
    }

    pub fn set_value(
        &mut self,
        value: Option<Moment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = value.map(|value| value.text(self.kind)).unwrap_or_default();
        self.write(text, window, cx);
    }

    /// Puts `text` in the field as typed, then reads it as `Enter` does: a filter shown again
    /// with what was typed.
    pub fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.write(text.to_owned(), window, cx);
        self.check(window, cx);
    }

    /// The text written as the field reads it, or what is wrong with it under the field.
    fn check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.value(cx) {
            Ok(value) => {
                self.problem = None;
                let text = value.map(|value| value.text(self.kind)).unwrap_or_default();
                if *self.text(cx) != *text {
                    self.write(text, window, cx);
                }
            }
            Err(problem) => self.problem = Some(problem),
        }
        cx.notify();
    }

    /// Replaces the text as typing would: `⌘Z` takes it back, and the change is told.
    fn write(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.problem = None;
        self.field
            .update(cx, |field, cx| field.replace_all(text, window, cx));
        cx.notify();
    }

    pub fn open_calendar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.calendar.is_some() {
            return;
        }
        self.dismissed_at = None;
        let value = self.value(cx).ok().flatten();
        let today = date_text::now(self.kind).date;
        let shown = value.map_or(today, |value| value.date);
        let opened = value.map_or(NaiveTime::MIN, |value| value.time);
        let mut subscriptions = Vec::new();
        let time = self.kind.has_time().then(|| {
            [opened.hour(), opened.minute(), opened.second()].map(|part| {
                let field = cx.new(|cx| {
                    let mut field = InputState::new(window, cx).placeholder("00");
                    field.set_value(format!("{part:02}"), window, cx);
                    field
                });
                subscriptions.push(cx.subscribe_in(
                    &field,
                    window,
                    |this, _, event, window, cx| match event {
                        InputEvent::Change => cx.notify(),
                        InputEvent::PressEnter { .. } => this.done(window, cx),
                        _ => {}
                    },
                ));
                field
            })
        });
        let focus = cx.focus_handle().tab_stop(true);
        window.focus(&focus, cx);
        self.calendar = Some(Calendar {
            focus,
            year: shown.year(),
            month: shown.month(),
            day: value.map(|value| value.date),
            time,
            opened,
            offset: value.and_then(|value| value.offset).or(self.kind.offset()),
            _subscriptions: subscriptions,
        });
        cx.notify();
    }

    /// Closes the calendar without writing; the focus goes back to the field.
    pub fn close_calendar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.calendar.take().is_some() {
            self.field.update(cx, |field, cx| field.focus(window, cx));
            cx.notify();
        }
    }

    fn dismiss(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        if self.calendar.take().is_some() {
            self.dismissed_at = Some(at);
            cx.notify();
        }
    }

    fn toggle_calendar(&mut self, click: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let down = match click {
            ClickEvent::Mouse(event) => Some(event.down.position),
            _ => None,
        };
        if down.is_some() && self.dismissed_at.take() == down {
            return;
        }
        if self.calendar.is_some() {
            self.close_calendar(window, cx);
        } else {
            self.open_calendar(window, cx);
        }
    }

    /// The draft as a value, when a day is picked and the time row reads.
    fn draft(&self, cx: &App) -> Option<Moment> {
        let calendar = self.calendar.as_ref()?;
        let date = calendar.day?;
        let time = match &calendar.time {
            None => NaiveTime::MIN,
            Some(parts) => {
                let [hour, minute, second] = parts_read(parts, cx)?;
                let nanos = if (hour, minute, second)
                    == (
                        calendar.opened.hour(),
                        calendar.opened.minute(),
                        calendar.opened.second(),
                    ) {
                    calendar.opened.nanosecond()
                } else {
                    0
                };
                NaiveTime::from_hms_nano_opt(hour, minute, second, nanos)?
            }
        };
        Some(Moment {
            date,
            time,
            offset: calendar.offset,
        })
    }

    /// Done: the draft goes into the field.
    pub fn done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.draft(cx) else {
            return;
        };
        self.write(draft.text(self.kind), window, cx);
        self.close_calendar(window, cx);
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.write(String::new(), window, cx);
        self.close_calendar(window, cx);
    }

    /// Now, or Today for a date: a date writes it, a time shows it in the draft.
    fn now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = date_text::now(self.kind);
        if !self.kind.has_time() {
            self.write(now.text(self.kind), window, cx);
            self.close_calendar(window, cx);
            return;
        }
        let Some(calendar) = self.calendar.as_mut() else {
            return;
        };
        calendar.day = Some(now.date);
        calendar.year = now.date.year();
        calendar.month = now.date.month();
        calendar.opened = now.time;
        calendar.offset = now.offset;
        if let Some(parts) = &calendar.time {
            let values = [now.time.hour(), now.time.minute(), now.time.second()];
            for (field, value) in parts.iter().zip(values) {
                field.update(cx, |field, cx| {
                    field.set_value(format!("{value:02}"), window, cx)
                });
            }
        }
        cx.notify();
    }

    fn pick(&mut self, date: NaiveDate, window: &mut Window, cx: &mut Context<Self>) {
        if !self.kind.has_time() {
            self.write(Moment::on(date, self.kind).text(self.kind), window, cx);
            self.close_calendar(window, cx);
            return;
        }
        if let Some(calendar) = self.calendar.as_mut() {
            calendar.day = Some(date);
            calendar.year = date.year();
            calendar.month = date.month();
            cx.notify();
        }
    }

    /// The keys move the picked day; the first press picks the day they start from: today,
    /// or the 1st of the month shown.
    fn step(&mut self, days: i64, cx: &mut Context<Self>) {
        let today = date_text::now(self.kind).date;
        let Some(calendar) = self.calendar.as_mut() else {
            return;
        };
        let next = match calendar.day {
            Some(day) => date_text::moved(day, days),
            None if (today.year(), today.month()) == (calendar.year, calendar.month) => today,
            None => NaiveDate::from_ymd_opt(calendar.year, calendar.month, 1).unwrap_or(today),
        };
        calendar.day = Some(next);
        calendar.year = next.year();
        calendar.month = next.month();
        cx.notify();
    }

    fn show_month(&mut self, by: i32, cx: &mut Context<Self>) {
        if let Some(calendar) = self.calendar.as_mut() {
            (calendar.year, calendar.month) =
                date_text::month_moved(calendar.year, calendar.month, by);
            cx.notify();
        }
    }

    fn name(&self, part: &str) -> SharedString {
        format!("{}-{part}", self.id).into()
    }

    fn calendar_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let label: SharedString = t!("date_picker.open").into();
        let side = self.size.height() - 6.;
        around(
            self.name("calendar-tip"),
            icon_button(
                self.name("calendar"),
                IconName::Calendar,
                ICON_SM,
                label.clone(),
            )
            .ghost()
            .size(px(side))
            .mr(px(-4.))
            .text_color(color(tokens(cx).fg2))
            .toggled(self.calendar.is_some())
            .on_click(
                cx.listener(|this, click, window, cx| this.toggle_calendar(click, window, cx)),
            ),
            Tooltip::new(self.name("calendar-tooltip"), label).keys("down"),
        )
    }

    fn render_calendar(&self, calendar: &Calendar, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let today = date_text::now(self.kind).date;
        let draft = self.draft(cx);
        let previous: SharedString = t!("date_picker.previous_month").into();
        let next: SharedString = t!("date_picker.next_month").into();
        let head = h_flex()
            .h(px(28.))
            .mb(px(4.))
            .gap(px(4.))
            .child(
                div()
                    .id(self.name("month"))
                    .test_support()
                    .flex_1()
                    .pl(px(4.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .aria_label(SharedString::from(date_text::month_head(
                        calendar.year,
                        calendar.month,
                    )))
                    .child(date_text::month_head(calendar.year, calendar.month)),
            )
            .child(around(
                self.name("previous-month-tip"),
                icon_button(
                    self.name("previous-month"),
                    IconName::ChevronLeft,
                    ICON_SM,
                    previous.clone(),
                )
                .ghost()
                .on_click(cx.listener(|this, _, _, cx| this.show_month(-1, cx))),
                Tooltip::new(self.name("previous-month-tooltip"), previous),
            ))
            .child(around(
                self.name("next-month-tip"),
                icon_button(
                    self.name("next-month"),
                    IconName::ChevronRight,
                    ICON_SM,
                    next.clone(),
                )
                .ghost()
                .on_click(cx.listener(|this, _, _, cx| this.show_month(1, cx))),
                Tooltip::new(self.name("next-month-tooltip"), next),
            ));

        let column = (CALENDAR_WIDTH - 2. * PADDING - 2. - 6. * GAP) / 7.;
        let mut days = v_flex()
            .id(self.name("days"))
            .test_support()
            .track_focus(&calendar.focus)
            .key_context(CALENDAR)
            .gap(px(GAP))
            .on_action(cx.listener(|this, _: &PreviousDay, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &NextDay, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousWeek, _, cx| this.step(-7, cx)))
            .on_action(cx.listener(|this, _: &NextWeek, _, cx| this.step(7, cx)))
            .child(
                h_flex()
                    .gap(px(GAP))
                    .children(date_text::weekday_heads().map(|head| {
                        div()
                            .w(px(column))
                            .h(px(WEEKDAY_HEIGHT))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(TEXT_XS))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color(tokens.fg2))
                            .child(head)
                    })),
            );
        for week in date_text::weeks(calendar.year, calendar.month) {
            let mut row = h_flex().gap(px(GAP));
            for date in week {
                let on = calendar.day == Some(date);
                let outside = date.month() != calendar.month;
                let is_today = date == today && !on;
                let hover = tokens.hover;
                let mut note = Vec::new();
                if date == today {
                    note.push(t!("date_picker.today_note"));
                }
                if outside {
                    note.push(t!("date_picker.other_month_note"));
                }
                row = row.child(
                    div()
                        .id(SharedString::from(format!(
                            "{}-day-{}",
                            self.id,
                            date.format("%Y-%m-%d")
                        )))
                        .test_support()
                        .aria_label(SharedString::from(date_text::day_label(date)))
                        .aria_selected(on)
                        .when(!note.is_empty(), |day| {
                            day.aria_description(SharedString::from(note.join(", ")))
                        })
                        .w(px(column))
                        .h(px(DAY_HEIGHT))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .map(|day| {
                            if on {
                                day.bg(color(tokens.accent))
                                    .text_color(color(tokens.accent_fg))
                                    .font_weight(FontWeight::SEMIBOLD)
                            } else if outside {
                                day.text_color(color(tokens.fg2))
                                    .opacity(0.55)
                                    .hover(move |style| style.bg(color(hover)))
                            } else {
                                day.hover(move |style| style.bg(color(hover)))
                            }
                        })
                        .when(is_today, |day| {
                            day.border_1().border_color(color(tokens.edge))
                        })
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.pick(date, window, cx)),
                        )
                        .child(date.day().to_string()),
                );
            }
            days = days.child(row);
        }

        let time_row = calendar.time.as_ref().map(|parts| {
            let err = color(tokens.err);
            let names = ["hour", "minute", "second"];
            let most = [23, 59, 59];
            let mut row = h_flex()
                .id(self.name("time"))
                .gap(px(4.))
                .mt(px(8.))
                .pt(px(8.))
                .border_t_1()
                .border_color(color(tokens.line))
                .text_color(color(tokens.fg2))
                .child(t!("date_picker.time").to_string());
            for ix in 0..3 {
                if ix > 0 {
                    row = row.child(":");
                }
                let bad = date_text::part(&parts[ix].read(cx).value(), most[ix]).is_none();
                row = row.child(
                    div()
                        .w(px(TIME_FIELD_WIDTH))
                        .text_color(color(tokens.fg))
                        .child(
                            super::input::input(&parts[ix], self.name(names[ix]), Size::Small)
                                .w_full()
                                .when(bad, |input| input.focus_bordered(false).border_color(err)),
                        ),
                );
            }
            row
        });

        let now_label: SharedString = if self.kind.has_time() {
            t!("date_picker.now").into()
        } else {
            t!("date_picker.today").into()
        };
        let behind = tokens.bg;
        let mut footer = h_flex()
            .gap(px(6.))
            .mt(px(8.))
            .child(
                small_button(self.name("now"), None, now_label, Look::Plain, behind, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.now(window, cx))),
            )
            .child(
                small_button(
                    self.name("clear"),
                    None,
                    t!("date_picker.clear"),
                    Look::Plain,
                    behind,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.clear(window, cx))),
            )
            .child(div().flex_1());
        if self.kind.has_time() {
            footer = footer.child(
                off(
                    small_button(
                        self.name("done"),
                        None,
                        t!("date_picker.done"),
                        Look::Primary,
                        behind,
                        cx,
                    ),
                    draft.is_none(),
                )
                .on_click(cx.listener(|this, _, window, cx| this.done(window, cx))),
            );
        }

        v_flex()
            .id(self.name("popup"))
            .test_support()
            .occlude()
            .w(px(CALENDAR_WIDTH))
            .p(px(PADDING))
            .bg(color(tokens.bg))
            .border_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT))
            .text_color(color(tokens.fg))
            .key_context(MENU)
            .on_action(cx.listener(|this, _: &Choose, window, cx| {
                if this.kind.has_time() {
                    this.done(window, cx);
                } else if let Some(day) = this.calendar.as_ref().and_then(|calendar| calendar.day) {
                    this.pick(day, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Close, window, cx| this.close_calendar(window, cx)))
            .on_mouse_down_out(
                cx.listener(|this, event: &MouseDownEvent, _, cx| this.dismiss(event.position, cx)),
            )
            .child(head)
            .child(days)
            .children(time_row)
            .child(footer)
    }
}

/// Under the field, 2 below it, where a menu is 4.
fn below(calendar: impl IntoElement) -> Div {
    div().absolute().top_full().left_0().child(
        deferred(
            anchored()
                .snap_to_window_with_margin(px(8.))
                .child(div().mt(px(2.)).child(calendar)),
        )
        .with_priority(2),
    )
}

fn parts_read(parts: &[Entity<InputState>; 3], cx: &App) -> Option<[u32; 3]> {
    let most = [23, 59, 59];
    let mut read = [0; 3];
    for ix in 0..3 {
        read[ix] = date_text::part(&parts[ix].read(cx).value(), most[ix])?;
    }
    Some(read)
}

impl Render for DatePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let err = color(tokens.err);
        let bad = self.problem.is_some();
        let focused = self.field.focus_handle(cx).is_focused(window);
        let open = self.calendar.is_some();
        let input = super::input::input(&self.field, self.name("input"), self.size)
            .w_full()
            .suffix(self.calendar_button(cx))
            .when(bad, |input| input.focus_bordered(false).border_color(err));
        let edge = if bad && (focused || open) {
            Some(tokens.err)
        } else if open {
            Some(tokens.accent)
        } else {
            None
        };
        let popup = self
            .calendar
            .as_ref()
            .map(|calendar| below(self.render_calendar(calendar, cx)));
        let problem = self.problem.map(|problem| {
            let text: SharedString = problem.text(self.kind).into();
            div()
                .id(self.name("problem"))
                .test_support()
                .aria_label(text.clone())
                .mt(px(3.))
                .text_size(px(TEXT_SM))
                .text_color(err)
                .child(text)
        });
        v_flex()
            .id(self.id.clone())
            .w_full()
            .child(
                div()
                    .relative()
                    .w_full()
                    .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                        this.open_calendar(window, cx);
                        cx.stop_propagation();
                    }))
                    .child(input)
                    // The ring is drawn over the field: a shadow under it shows through the
                    // field's background, which is not opaque in the dark theme.
                    .when_some(edge, |field, edge| {
                        field.child(
                            div()
                                .absolute()
                                .inset(px(-1.))
                                .border_1()
                                .border_color(color(edge)),
                        )
                    })
                    .children(popup),
            )
            .children(problem)
    }
}
