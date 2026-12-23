//! The light and dark themes: the colors of the app, with the fonts of Settings. The app follows
//! the macOS appearance unless Settings picks one.

use std::rc::Rc;

use gpui_kit::base::TypographyTokens;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::highlighter::{HighlightThemeStyle, SyntaxColors, ThemeStyle};
use gpui_kit::component::theme::{Colorize as _, Theme, ThemeConfig, ThemeConfigColors, ThemeMode};
use gpui_kit::{App, Global, Hsla, Rgba, SharedString, Window, rgba};
use qd_store::EnvironmentColor;

use crate::{fonts, settings};

/// Colors as `0xRRGGBBAA`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tokens {
    pub bg: u32,
    pub chrome: u32,
    pub side: u32,
    pub panel: u32,
    pub hover: u32,
    pub line: u32,
    pub grid: u32,
    /// Borders of inputs, pickers, plain buttons and checkboxes: 3:1 on the backgrounds.
    pub edge: u32,
    pub fg: u32,
    /// The only other text color.
    pub fg2: u32,
    pub accent: u32,
    pub accent_fg: u32,
    pub sel: u32,
    pub sel_strong: u32,
    pub err: u32,
    pub warn: u32,
    /// Edited cells and the edit bar.
    pub edit: u32,
    pub ok: u32,
    /// The background of the statement at the cursor.
    pub run: u32,
    /// Every match of Find, and the one it is at: painted solid over `bg`, see [`solid`].
    pub find: u32,
    pub find_cur: u32,
    pub kw: u32,
    pub func: u32,
    pub str: u32,
    pub num: u32,
    pub com: u32,
    pub op: u32,
}

pub const LIGHT: Tokens = Tokens {
    bg: 0xFFFFFFFF,
    chrome: 0xEBEBEBFF,
    side: 0xF4F4F4FF,
    panel: 0xF4F4F4FF,
    hover: 0x0000000D,
    line: 0xD6D6D6FF,
    grid: 0xE8E8E8FF,
    edge: 0x8C8C8CFF,
    fg: 0x141414FF,
    fg2: 0x555555FF,
    accent: 0x1F1F1FFF,
    accent_fg: 0xFFFFFFFF,
    sel: 0x0000000F,
    sel_strong: 0x0000001C,
    err: 0xC2352BFF,
    warn: 0x9A6200FF,
    edit: 0x9A62001F,
    ok: 0x2B7748FF,
    run: 0xF3F3F3FF,
    find: 0xD6A00024,
    find_cur: 0xD6A00038,
    kw: 0x0A5AA8FF,
    func: 0x7A3E97FF,
    str: 0xA04C15FF,
    num: 0x0A7768FF,
    com: 0x8A8F95FF,
    op: 0x575C62FF,
};

pub const DARK: Tokens = Tokens {
    bg: 0x1C1C1EFF,
    chrome: 0x2B2B2EFF,
    side: 0x232325FF,
    panel: 0x232325FF,
    hover: 0xFFFFFF0F,
    line: 0x3A3A3DFF,
    grid: 0x2C2C2FFF,
    edge: 0x6E6E73FF,
    fg: 0xEDEDEDFF,
    fg2: 0xA8A8ADFF,
    accent: 0xEDEDEDFF,
    accent_fg: 0x141414FF,
    sel: 0xFFFFFF12,
    sel_strong: 0xFFFFFF21,
    err: 0xF0726AFF,
    warn: 0xE3B04BFF,
    edit: 0xE3B04B29,
    ok: 0x5CC28AFF,
    run: 0x26262AFF,
    find: 0xE3B04B24,
    find_cur: 0xE3B04B33,
    kw: 0x6CB4FFFF,
    func: 0xD0A6FFFF,
    str: 0xF2A86AFF,
    num: 0x5AD3BDFF,
    com: 0x6F757CFF,
    op: 0xA4A9AFFF,
};

/// UI text is 13 px; so is code, unless Settings changes it.
pub const FONT_SIZE: f32 = 13.;

/// The four type sizes: dialog titles, UI text, secondary text (footer, status bar, hints, grid
/// cells), and small labels (section heads, environment labels, column types).
pub const TEXT_LG: f32 = 14.;
pub const TEXT: f32 = FONT_SIZE;
pub const TEXT_SM: f32 = 12.;
pub const TEXT_XS: f32 = 11.;

/// The app's name in About, the one size off the scale.
pub const TEXT_TITLE: f32 = 18.;

/// The three icon sizes: toolbar, tree, menus and buttons with a label; inside the thick bars (tab
/// close, status bar, footer, inputs); empty states and warnings.
pub const ICON: f32 = 16.;
pub const ICON_SM: f32 = 14.;
pub const ICON_LG: f32 = 20.;
/// The sort arrow beside a column name: the header has no room for more.
pub const ICON_XS: f32 = 12.;

/// Click targets: everything clickable, and buttons of the toolbar and dialogs.
pub const HIT: f32 = 24.;
pub const HIT_LG: f32 = 28.;

/// The status bar and the line under the grid: room for a 24 px button.
pub const BAR_HEIGHT: f32 = 28.;

/// The tokens of the appearance in use.
pub fn tokens(cx: &App) -> &'static Tokens {
    if Theme::global(cx).is_dark() {
        &DARK
    } else {
        &LIGHT
    }
}

/// Secondary text: `fg2`, or `fg` on a selected row, where `fg2` falls under 4.5:1 in dark.
pub fn secondary(selected: bool, tokens: &Tokens) -> u32 {
    if selected { tokens.fg } else { tokens.fg2 }
}

pub fn color(token: u32) -> Hsla {
    rgba(token).into()
}

/// `token` mixed over the opaque `under`, as an opaque color: a tint that replaces what is under it
/// rather than adding to it.
pub fn solid(token: u32, under: u32) -> u32 {
    let alpha = (token & 0xFF) as f32 / 255.;
    let channel = |value: u32, shift: u32| ((value >> shift) & 0xFF) as f32;
    [24, 16, 8].into_iter().fold(0, |rgb, shift| {
        let mixed = channel(token, shift) * alpha + channel(under, shift) * (1. - alpha);
        rgb << 8 | mixed.round() as u32
    }) << 8
        | 0xFF
}

/// The colors an environment can have, light then dark.
pub fn environment_color(environment: EnvironmentColor, cx: &App) -> Hsla {
    color(environment_rgba(environment, Theme::global(cx).is_dark()))
}

/// [`environment_color`] as `0xRRGGBBAA`.
pub fn environment_rgba(environment: EnvironmentColor, dark: bool) -> u32 {
    let (light, night) = match environment {
        EnvironmentColor::Red => (0xC2352BFF, 0xE5564BFF),
        EnvironmentColor::Orange => (0xB84F0FFF, 0xE8823CFF),
        EnvironmentColor::Amber => (0x9A6800FF, 0xD9A12AFF),
        EnvironmentColor::Green => (0x2B7748FF, 0x4CAF77FF),
        EnvironmentColor::Teal => (0x0E7670FF, 0x3DB8AEFF),
        EnvironmentColor::Blue => (0x2563C9FF, 0x5B93F0FF),
        EnvironmentColor::Purple => (0x7B4CC0FF, 0xA985E8FF),
        EnvironmentColor::Gray => (0x6B7178FF, 0x8A9097FF),
    };
    if dark { night } else { light }
}

/// Text on an environment color.
pub fn on_environment_color(cx: &App) -> Hsla {
    color(if Theme::global(cx).is_dark() {
        0x15171AFF
    } else {
        0xFFFFFFFF
    })
}

/// Code text: the size of Settings, which the theme keeps as its `mono_font_size`.
pub fn code_text(cx: &App) -> f32 {
    f32::from(cx.theme().mono_font_size)
}

/// Code a step smaller, as the grid and the SQL in dialogs are.
pub fn code_text_sm(cx: &App) -> f32 {
    code_text(cx) - 1.
}

/// 13 → 20, as before Settings.
pub fn editor_line(cx: &App) -> f32 {
    code_text(cx) + 7.
}

/// 12 → 22, as before Settings.
pub fn grid_row(cx: &App) -> f32 {
    code_text_sm(cx) + 10.
}

pub fn code_font(cx: &App) -> SharedString {
    cx.theme().mono_font_family.clone()
}

/// `QD_APPEARANCE=light` or `dark` pins the theme: to look at one without changing macOS. It
/// wins over Settings. Read once, into a global that tests can set.
const APPEARANCE_VARIABLE: &str = "QD_APPEARANCE";

pub struct Pinned(pub Option<ThemeMode>);

impl Global for Pinned {}

pub fn pinned(cx: &App) -> Option<ThemeMode> {
    cx.try_global::<Pinned>().and_then(|pinned| pinned.0)
}

/// Installs both themes with the fonts of Settings, and picks the mode.
pub fn init(cx: &mut App) {
    if !cx.has_global::<Pinned>() {
        let pinned = match std::env::var(APPEARANCE_VARIABLE).ok().as_deref() {
            Some("light") => Some(ThemeMode::Light),
            Some("dark") => Some(ThemeMode::Dark),
            _ => None,
        };
        cx.set_global(Pinned(pinned));
    }
    apply(cx);
}

/// After a change in Settings: every window redraws with it.
pub fn apply(cx: &mut App) {
    let settings = settings::get(cx);
    let ui_family = ui_font_in_use(&settings.ui_font);
    let family = font_in_use(&settings.font);
    let size = f32::from(settings.size);
    let with_font = |mut config: ThemeConfig| {
        config.font_family = Some(ui_family.clone());
        config.mono_font_family = Some(family.clone());
        config.mono_font_size = Some(size);
        Rc::new(config)
    };
    let theme = Theme::global_mut(cx);
    theme.light_theme = with_font(config(&LIGHT, ThemeMode::Light));
    theme.dark_theme = with_font(config(&DARK, ThemeMode::Dark));
    let chosen = match settings.theme {
        settings::Theme::System => None,
        settings::Theme::Light => Some(ThemeMode::Light),
        settings::Theme::Dark => Some(ThemeMode::Dark),
    };
    match pinned(cx).or(chosen) {
        Some(mode) => Theme::change(mode, None, cx),
        None => Theme::sync_system_appearance(None, cx),
    }
}

pub fn follow_appearance(window: &mut Window, cx: &mut App) {
    if pinned(cx).is_none() && settings::get(cx).theme == settings::Theme::System {
        Theme::sync_system_appearance(Some(window), cx);
    }
}

/// Settings hold only names of the Font list.
fn font_in_use(chosen: &str) -> SharedString {
    fonts::choice(chosen)
        .or_else(|| fonts::choice(fonts::DEFAULT))
        .map_or_else(
            || TypographyTokens::default().mono,
            |choice| choice.family.into(),
        )
}

/// Named even for the system font: a theme without a family keeps the one before.
fn ui_font_in_use(chosen: &str) -> SharedString {
    fonts::ui_choice(chosen)
        .unwrap_or(&fonts::UI_CHOICES[0])
        .family
        .into()
}

pub fn config(t: &Tokens, mode: ThemeMode) -> ThemeConfig {
    let c = |token: u32| -> Option<SharedString> { Some(hex(color(token)).into()) };
    let shade = |token: u32, amount: f32| -> Option<SharedString> {
        let color = color(token);
        let shaded = if mode.is_dark() {
            color.lighten(amount)
        } else {
            color.darken(amount)
        };
        Some(hex(shaded).into())
    };

    let mut colors = ThemeConfigColors::default();
    colors.background = c(t.bg);
    colors.foreground = c(t.fg);
    colors.border = c(t.line);
    colors.input = c(t.edge);
    colors.ring = c(t.accent);
    colors.caret = c(t.accent);
    colors.selection = c(t.sel_strong);
    colors.muted = c(t.panel);
    colors.muted_foreground = c(t.fg2);
    colors.accent = c(t.hover);
    colors.accent_foreground = c(t.fg);
    colors.popover = c(t.bg);
    colors.popover_foreground = c(t.fg);
    colors.link = c(t.accent);
    colors.link_hover = c(t.accent);
    colors.link_active = c(t.accent);

    colors.primary = c(t.accent);
    colors.primary_hover = shade(t.accent, 0.08);
    colors.primary_active = shade(t.accent, 0.14);
    colors.primary_foreground = c(t.accent_fg);
    colors.button_primary = colors.primary.clone();
    colors.button_primary_hover = colors.primary_hover.clone();
    colors.button_primary_active = colors.primary_active.clone();
    colors.button_primary_foreground = colors.primary_foreground.clone();
    colors.secondary = c(t.bg);
    colors.secondary_hover = c(t.panel);
    colors.secondary_active = c(t.chrome);
    colors.secondary_foreground = c(t.fg);
    colors.button = c(t.bg);
    colors.button_hover = c(t.panel);
    colors.button_active = c(t.chrome);
    colors.button_foreground = c(t.fg);

    colors.danger = c(t.err);
    colors.danger_hover = shade(t.err, 0.08);
    colors.danger_active = shade(t.err, 0.14);
    colors.danger_foreground = c(t.accent_fg);
    colors.warning = c(t.warn);
    colors.warning_foreground = c(t.accent_fg);
    colors.success = c(t.ok);
    colors.success_foreground = c(t.accent_fg);
    colors.info = c(t.accent);
    colors.info_foreground = c(t.accent_fg);

    colors.title_bar = c(t.chrome);
    colors.title_bar_border = c(t.line);
    colors.status_bar = c(t.chrome);
    colors.status_bar_border = c(t.line);
    colors.sidebar = c(t.side);
    colors.sidebar_border = c(t.line);
    colors.sidebar_foreground = c(t.fg);
    colors.sidebar_accent = c(t.hover);
    colors.sidebar_accent_foreground = c(t.fg);
    colors.sidebar_primary = c(t.accent);
    colors.sidebar_primary_foreground = c(t.accent_fg);
    colors.tab_bar = c(t.panel);
    colors.tab = c(t.panel);
    colors.tab_foreground = c(t.fg2);
    colors.tab_active = c(t.bg);
    colors.tab_active_foreground = c(t.fg);
    colors.list = c(t.side);
    colors.list_hover = c(t.hover);
    colors.list_active = c(t.sel_strong);
    colors.list_active_border = c(t.sel_strong);
    colors.table = c(t.bg);
    colors.table_head = c(t.panel);
    colors.table_head_foreground = c(t.fg);
    colors.table_row_border = c(t.grid);
    colors.table_hover = c(t.hover);
    colors.table_active = c(t.sel);
    colors.table_active_border = c(t.accent);
    colors.scrollbar = Some("#00000000".into());
    colors.scrollbar_thumb = c(t.edge);
    colors.scrollbar_thumb_hover = c(t.fg2);
    colors.drag_border = c(t.accent);

    let mut highlight = HighlightThemeStyle::default();
    highlight.editor_background = Some(color(t.bg));
    highlight.editor_foreground = Some(color(t.fg));
    highlight.editor_line_number = Some(color(t.fg2));
    highlight.editor_active_line_number = Some(color(t.fg2));
    highlight.syntax = syntax(t);

    let mut config = ThemeConfig::default();
    config.name = match mode {
        ThemeMode::Light => "querydo light".into(),
        ThemeMode::Dark => "querydo dark".into(),
    };
    config.mode = mode;
    config.font_size = Some(FONT_SIZE);
    config.mono_font_size = Some(f32::from(settings::DEFAULT_SIZE));
    config.radius = Some(0);
    config.radius_lg = Some(0);
    config.window_radius = Some(0);
    config.shadow = Some(false);
    config.colors = colors;
    config.highlight = Some(highlight);
    config
}

/// The names `crate::highlight` gives tokens, with their colors.
fn syntax(t: &Tokens) -> SyntaxColors {
    let style = |token: u32, italic: bool| -> Option<ThemeStyle> {
        let mut style = serde_json::json!({ "color": hex(color(token)) });
        if italic {
            style["font_style"] = "italic".into();
        }
        Some(serde_json::from_value(style).expect("a color and a font style"))
    };
    let mut syntax = SyntaxColors::default();
    syntax.keyword = style(t.kw, false);
    syntax.function = style(t.func, false);
    syntax.string = style(t.str, false);
    syntax.number = style(t.num, false);
    syntax.comment = style(t.com, true);
    syntax.operator = style(t.op, false);
    syntax.punctuation_delimiter = style(t.op, false);
    // The value panel: JSON keys as `.k`, a hex dump's offsets and characters as `.of` and `.as`.
    syntax.property = style(t.kw, false);
    syntax.label = style(t.fg2, false);
    syntax
}

fn hex(color: Hsla) -> String {
    let Rgba { r, g, b, a } = color.into();
    let byte = |value: f32| (value * 255.).round() as u8;
    format!(
        "#{:02X}{:02X}{:02X}{:02X}",
        byte(r),
        byte(g),
        byte(b),
        byte(a)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Code keeps 4.5:1 on a match and on the match Find is at, the tint painted solid over `bg` in
    /// place of the statement's band. Comments are under 4.5:1 on `bg` already.
    #[test]
    fn code_reads_on_the_find_tints() {
        for (name, t) in [("light", &LIGHT), ("dark", &DARK)] {
            let opaque = |token: u32| token >> 8;
            for (tint, token) in [("find", t.find), ("find_cur", t.find_cur)] {
                let under = solid(token, t.bg) >> 8;
                assert_eq!(under, over(token, opaque(t.bg)), "{name}: {tint}");
                for (text, color) in [
                    ("fg", t.fg),
                    ("kw", t.kw),
                    ("fn", t.func),
                    ("str", t.str),
                    ("num", t.num),
                    ("op", t.op),
                ] {
                    let ratio = contrast(opaque(color), under);
                    assert!(ratio >= 4.5, "{name}: {text} on {tint} is {ratio:.2}:1");
                }
            }
        }
    }

    #[test]
    fn themes_are_square_and_flat() {
        for (tokens, mode) in [(&LIGHT, ThemeMode::Light), (&DARK, ThemeMode::Dark)] {
            let config = config(tokens, mode);
            assert_eq!(config.mode, mode);
            assert_eq!(
                (config.radius, config.radius_lg, config.shadow),
                (Some(0), Some(0), Some(false))
            );
            assert_eq!(config.font_size, Some(13.));
        }
    }

    /// `token` painted over the opaque `under`, as `0xRRGGBB`.
    fn over(token: u32, under: u32) -> u32 {
        let alpha = (token & 0xFF) as f64 / 255.;
        let channel = |value: u32, shift: u32| ((value >> shift) & 0xFF) as f64;
        [24, 16, 8].into_iter().fold(0, |rgb, shift| {
            let mixed = channel(token, shift) * alpha + channel(under, shift - 8) * (1. - alpha);
            rgb << 8 | mixed.round() as u32
        })
    }

    /// WCAG 2 contrast ratio of two `0xRRGGBB` colors.
    fn contrast(a: u32, b: u32) -> f64 {
        let luminance = |rgb: u32| {
            let linear = |shift: u32| {
                let c = ((rgb >> shift) & 0xFF) as f64 / 255.;
                if c <= 0.03928 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_and_borders_read_on_every_background() {
        for (name, t) in [("light", &LIGHT), ("dark", &DARK)] {
            let opaque = |token: u32| token >> 8;
            let backgrounds = [
                ("bg", opaque(t.bg)),
                ("side", opaque(t.side)),
                ("panel", opaque(t.panel)),
                ("chrome", opaque(t.chrome)),
                ("run", opaque(t.run)),
                ("hover on side", over(t.hover, opaque(t.side))),
                ("sel on bg", over(t.sel, opaque(t.bg))),
            ];
            let selected_row = over(t.sel_strong, opaque(t.side));
            for (under, background) in backgrounds {
                for (text, token) in [("fg", t.fg), ("fg2", t.fg2)] {
                    let ratio = contrast(opaque(token), background);
                    assert!(ratio >= 4.5, "{name}: {text} on {under} is {ratio:.2}:1");
                }
            }
            for selected in [false, true] {
                let under = if selected {
                    selected_row
                } else {
                    opaque(t.side)
                };
                let ratio = contrast(opaque(secondary(selected, t)), under);
                assert!(
                    ratio >= 4.5,
                    "{name}: secondary text, selected {selected}: {ratio:.2}:1"
                );
            }
            let on_accent = contrast(opaque(t.accent_fg), opaque(t.accent));
            assert!(
                on_accent >= 4.5,
                "{name}: accent_fg on accent is {on_accent:.2}:1"
            );
            for (under, background) in &backgrounds[..3] {
                let ratio = contrast(opaque(t.edge), *background);
                assert!(ratio >= 3., "{name}: edge on {under} is {ratio:.2}:1");
            }
        }
    }

    /// Sizes go through the constants above, so one written as a number (12.5, say) can't slip off
    /// the scale.
    #[test]
    fn every_text_size_is_a_constant() {
        fn scan(dir: &std::path::Path, found: &mut Vec<String>, seen: &mut usize) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    scan(&path, found, seen);
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                for (number, line) in text.lines().enumerate() {
                    for (at, needle) in line.match_indices("text_size(") {
                        *seen += 1;
                        let rest = &line[at + needle.len()..];
                        let rest = rest.strip_prefix("px(").unwrap_or(rest).trim_start();
                        if rest.starts_with(|c: char| c.is_ascii_digit()) {
                            let path = path.strip_prefix(env!("CARGO_MANIFEST_DIR")).unwrap();
                            found.push(format!("{}:{}", path.display(), number + 1));
                        }
                    }
                }
            }
        }
        let (mut found, mut seen) = (Vec::new(), 0);
        scan(
            std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src")),
            &mut found,
            &mut seen,
        );
        assert!(seen > 50, "{seen} calls of text_size");
        assert!(found.is_empty(), "use TEXT_* of theme.rs: {found:#?}");
    }

    /// The knob of a switch that is on reads on its track in both themes.
    #[test]
    fn the_knob_of_a_switch_that_is_on_reads_on_its_track() {
        for (name, t) in [("light", &LIGHT), ("dark", &DARK)] {
            let (track, knob) = crate::ui::toggle::switch_colors(true, t);
            let ratio = contrast(knob >> 8, track >> 8);
            assert!(ratio >= 3., "{name}: knob on track is {ratio:.2}:1");
        }
    }

    #[test]
    fn contrast_matches_the_known_ratios() {
        assert!((contrast(0x000000, 0xFFFFFF) - 21.).abs() < 1e-9);
        assert!((contrast(0x777777, 0x777777) - 1.).abs() < 1e-9);
        // A faint text this theme once had: 2.88:1 on the old sidebar.
        assert!((contrast(0x8A8F95, 0xF1F1EE) - 2.88).abs() < 0.01);
        assert_eq!(over(0x00000080, 0xFFFFFF), 0x7F7F7F);
    }

    #[test]
    fn hex_keeps_the_token() {
        for t in [&LIGHT, &DARK] {
            for value in [
                t.bg,
                t.chrome,
                t.side,
                t.panel,
                t.hover,
                t.line,
                t.grid,
                t.edge,
                t.fg,
                t.fg2,
                t.accent,
                t.accent_fg,
                t.sel,
                t.sel_strong,
                t.err,
                t.warn,
                t.ok,
                t.run,
                t.kw,
                t.func,
                t.str,
                t.num,
                t.com,
                t.op,
            ] {
                let rgb = &hex(color(value))[1..7];
                assert_eq!(u32::from_str_radix(rgb, 16), Ok(value >> 8));
            }
        }
    }
}
