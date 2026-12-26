//! Tooltips: one look, `bg` in a 1 px `line`, 12 px text, 5 and 8 of padding, square, no shadow, at
//! most 360 wide and then on more lines. A button with only an icon says its name and its keys; a
//! control that is off says why. gpui-component's tooltip is not used.

use std::ops::Range;

use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::label;
use crate::theme::{TEXT_SM, code_font, code_text_sm, color, tokens};

const MAX_WIDTH: f32 = 360.;
const PADDING_X: f32 = 8.;

#[derive(Clone)]
pub struct Tooltip {
    id: ElementId,
    text: SharedString,
    /// The bytes of `text` in bold.
    bold: Range<usize>,
    lines: Vec<SharedString>,
    note: Option<SharedString>,
    keys: Option<SharedString>,
    code: bool,
    max_width: f32,
}

impl Tooltip {
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            bold: 0..0,
            lines: Vec::new(),
            note: None,
            keys: None,
            code: false,
            max_width: MAX_WIDTH,
        }
    }

    /// The keys after the text, as a binding of the table writes them: `cmd-y` shows `⌘Y`, and
    /// `Ctrl+Y` on Linux.
    pub fn keys(mut self, binding: &str) -> Self {
        self.keys = Some(crate::shortcuts::label(binding).into());
        self
    }

    /// The first `len` bytes of the text in bold.
    pub fn bold(self, len: usize) -> Self {
        self.bold_in(0..len)
    }

    pub fn bold_in(mut self, range: Range<usize>) -> Self {
        let end = range.end.min(self.text.len());
        self.bold = range.start.min(end)..end;
        self
    }

    /// Another line, in the text's color.
    pub fn line(mut self, text: impl Into<SharedString>) -> Self {
        self.lines.push(text.into());
        self
    }

    /// A last line in the secondary color: what a click does.
    pub fn note(mut self, text: impl Into<SharedString>) -> Self {
        self.note = Some(text.into());
        self
    }

    /// SQL: the code font of Settings, a pixel smaller than code.
    pub fn code(mut self) -> Self {
        self.code = true;
        self
    }

    /// Wider than the 360 of other tooltips, for a long text that is read whole.
    pub fn max_width(mut self, width: f32) -> Self {
        self.max_width = width;
        self
    }

    /// For `StatefulInteractiveElement::tooltip`.
    pub fn build(self) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        move |_, cx| cx.new(|_| self.clone()).into()
    }

    fn label(&self) -> SharedString {
        let mut label = self.text.to_string();
        // The note says what a click does; the label says what the tooltip shows.
        for line in &self.lines {
            label.push('\n');
            label.push_str(line);
        }
        if let Some(keys) = &self.keys {
            label.push(' ');
            label.push_str(keys);
        }
        label.into()
    }

    /// GPUI lays a tooltip out at its narrowest, where text never wraps: a text wider than the
    /// tooltip's room gets the full width to wrap in.
    fn too_wide(&self, family: &SharedString, size: Pixels, window: &Window) -> bool {
        let room = px(self.max_width - 2. * PADDING_X - 2.);
        self.text
            .split('\n')
            .chain(
                self.lines
                    .iter()
                    .chain(&self.note)
                    .map(|line| line.as_ref()),
            )
            .any(|line| {
                let run = TextRun {
                    len: line.len(),
                    font: font(family.clone()),
                    color: Hsla::default(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped =
                    window
                        .text_system()
                        .shape_line(line.to_string().into(), size, &[run], None);
                shaped.width > room
            })
    }
}

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let (family, size) = if self.code {
            (code_font(cx), code_text_sm(cx))
        } else {
            (cx.theme().font_family.clone(), TEXT_SM)
        };
        let wide = self.too_wide(&family, px(size), window);
        let bold = Some(self.bold.clone()).filter(|bold| !bold.is_empty());
        let head = StyledText::new(self.text.clone()).with_highlights(bold.map(|bold| {
            (
                bold,
                HighlightStyle {
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..Default::default()
                },
            )
        }));
        let text = v_flex()
            .min_w_0()
            .when(wide, |text| text.flex_1())
            .child(head)
            .children(self.lines.clone())
            .when_some(self.note.clone(), |text, note| {
                text.child(div().text_color(color(tokens.fg2)).child(note))
            });
        h_flex()
            .id(self.id.clone())
            .test_support()
            .aria_label(self.label())
            .items_start()
            .gap(px(12.))
            .max_w(px(self.max_width))
            .when(wide, |tip| tip.w(px(self.max_width)))
            .py(px(5.))
            .px(px(PADDING_X))
            .bg(color(tokens.bg))
            .border_1()
            .border_color(color(tokens.line))
            .text_color(color(tokens.fg))
            .font_family(family)
            .text_size(px(size))
            .line_height(relative(1.45))
            .when(self.code, |tip| {
                tip.font_features(FontFeatures::disable_ligatures())
            })
            .child(text)
            .when_some(self.keys.clone(), |tip, keys| {
                tip.child(label::kbd(keys).ml_auto())
            })
    }
}

/// gpui-component's buttons take no tooltip but their own: the tooltip goes on a box around.
pub fn around(id: impl Into<ElementId>, control: impl IntoElement, tip: Tooltip) -> Stateful<Div> {
    div().id(id).flex_none().child(control).tooltip(tip.build())
}
