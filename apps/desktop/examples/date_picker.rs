//! The date and time picker in a window of its own, to look at outside the app. It is not in the
//! `.app`.
//!
//! `QD_APPEARANCE=dark cargo run -p qd-desktop --example date_picker`

use chrono::FixedOffset;
use gpui_kit::*;
use qd_desktop::date_text::Kind;
use qd_desktop::ui::Size;
use qd_desktop::ui::date_picker::DatePicker;
use qd_desktop::{AppAssets, fonts, theme};

struct Sheet {
    stamp: Entity<DatePicker>,
    wrong: Entity<DatePicker>,
    open: Entity<DatePicker>,
    zoned: Entity<DatePicker>,
    date: Entity<DatePicker>,
}

impl Sheet {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ict = FixedOffset::east_opt(7 * 3600).unwrap();
        let regular = (Kind::DateTime, Size::Regular);
        let stamp = picker("stamp", regular, "2026-12-04 14:30", window, cx);
        let wrong = picker("wrong", regular, "2026-13-04", window, cx);
        let open = picker("open", regular, "2026-12-04 14:30", window, cx);
        let zoned = (Kind::Zoned(ict), Size::Small);
        let zoned = picker("zoned", zoned, "2026-12-04 14:30", window, cx);
        let date = picker("date", (Kind::Date, Size::Small), "2026-12-04", window, cx);
        open.update(cx, |open, cx| open.open_calendar(window, cx));
        Self {
            stamp,
            wrong,
            open,
            zoned,
            date,
        }
    }
}

fn picker(
    id: &'static str,
    (kind, size): (Kind, Size),
    text: &str,
    window: &mut Window,
    cx: &mut Context<Sheet>,
) -> Entity<DatePicker> {
    let picker = cx.new(|cx| DatePicker::new(id, kind, size, window, cx));
    picker.update(cx, |picker, cx| picker.set_text(text, window, cx));
    picker
}

impl Render for Sheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme::tokens(cx);
        div()
            .size_full()
            .p(px(24.))
            .flex()
            .gap(px(32.))
            .bg(theme::color(tokens.bg))
            .text_color(theme::color(tokens.fg))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(div().w(px(240.)).child(self.stamp.clone()))
                    .child(div().w(px(240.)).child(self.wrong.clone()))
                    .child(div().w(px(268.)).child(self.zoned.clone()))
                    .child(div().w(px(160.)).child(self.date.clone())),
            )
            .child(div().w(px(268.)).child(self.open.clone()))
    }
}

fn main() {
    gpui_kit::application().with_assets(AppAssets).run(|cx| {
        gpui_kit::init(cx);
        gpui_kit::component::set_locale("en");
        fonts::load(cx);
        theme::init(cx);
        qd_desktop::bind_keys(cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(640.), px(460.)),
                cx,
            ))),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| Sheet::new(window, cx))
        })
        .unwrap();
        cx.activate(true);
    });
}
