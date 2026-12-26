//! Settings: its pages, what they change and the file they write.

use std::path::Path;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::theme::ThemeMode;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    Action as _, AnyWindowHandle, App, AppContext as _, ElementId, KeyBinding, TestAppContext,
    Window, px, size,
};
use qd_desktop::ShowSettings;
use qd_desktop::fonts;
use qd_desktop::settings::{self, AppSettings};
use qd_desktop::shortcuts::{self, Group, SHORTCUTS};
use qd_desktop::theme::{self, Pinned};

#[allow(dead_code)]
mod common;

use common::*;

const PAGES: [&str; 4] = ["Appearance", "Editor", "Keyboard Shortcuts", "Environments"];

fn page(ix: usize) -> ElementId {
    ("settings-page", ix).into()
}

fn size_of(window: &Window, id: impl Into<ElementId>) -> (f32, f32) {
    let bounds = window.find(id).bounds();
    (f32::from(bounds.size.width), f32::from(bounds.size.height))
}

fn settings_file(dir: &Path) -> String {
    std::fs::read_to_string(dir.join(settings::FILE_NAME)).unwrap_or_default()
}

/// A window whose settings live in `dir`, as the app reads them at start; `before` runs first,
/// for globals that tests set in place of the machine.
fn open_with(
    cx: &mut TestAppContext,
    dir: &Path,
    before: impl FnOnce(&mut App),
) -> AnyWindowHandle {
    cx.update(|cx| {
        before(cx);
        cx.set_global(AppSettings::open(dir));
    });
    open(cx, &store(&[]))
}

async fn open_settings(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| {
        window.dispatch_action(ShowSettings.boxed_clone(), cx)
    });
    settle(cx, window, "Settings", |window, _| {
        shows(window, "settings-dialog")
    })
    .await;
}

fn show_page(window: &mut Window, ix: usize, cx: &mut App) {
    window.click(page(ix), cx);
    window.render_frame(cx);
}

/// About querydo opens from the menus on both systems (Help on Linux), so the pages of Settings end
/// with Environments, with no About row under them.
#[gpui_kit::test]
async fn settings_has_no_about_row(cx: &mut TestAppContext) {
    let dir = empty_dir();
    let window = open_with(cx, &dir, |_| {});
    open_settings(cx, window).await;
    act(cx, window, |window, _| {
        assert!(window.try_find("settings-about").is_none());
        assert_eq!(label(window, page(PAGES.len() - 1)), "Environments");
    });
}

#[gpui_kit::test]
async fn settings_opens_from_the_menu_key_and_keeps_its_size(cx: &mut TestAppContext) {
    let dir = empty_dir();
    let window = open_with(cx, &dir, |_| {});
    act(cx, window, |window, cx| keys(window, &["cmd-,"], cx));
    act(cx, window, |window, cx| {
        assert!(shows(window, "settings-dialog"), "⌘, opens Settings");
        assert_eq!(label(window, "settings-done"), "Done");
        let pages: Vec<_> = (0..4).map(|ix| label(window, page(ix))).collect();
        assert_eq!(pages, PAGES);
        assert_eq!(window.find(page(0)).selected(), Some(true));
        let panel = size_of(window, "settings-dialog");
        assert_eq!(panel.0, 880.);
        assert_eq!(size_of(window, "settings-body").1, 520.);
        for (ix, name) in PAGES.into_iter().enumerate() {
            show_page(window, ix, cx);
            assert_eq!(window.find(page(ix)).selected(), Some(true));
            assert_eq!(
                size_of(window, "settings-dialog"),
                panel,
                "{name} keeps the size"
            );
            let (width, height) = size_of(window, page(ix));
            assert!(width >= 24. && height == 24., "{width} x {height}");
        }
        assert_eq!(size_of(window, "settings-done").1, 28.);
        show_page(window, 0, cx);
        for id in ["theme-system", "theme-light", "theme-dark"] {
            let (width, height) = size_of(window, id);
            assert!(width >= 24. && height == 24., "{id}: {width} x {height}");
        }
        show_page(window, 1, cx);
        assert_eq!(size_of(window, "font-picker"), (280., 28.));
        assert_eq!(size_of(window, "size-picker"), (96., 28.));
        window.click("size-picker", cx);
        window.render_frame(cx);
        let (width, height) = size_of(window, ("size-option", 13usize));
        assert!(width >= 24. && height == 24., "{width} x {height}");
        keys(window, &["escape"], cx);
        assert!(!shows(window, "size-menu"), "Esc closes the menu first");
        assert!(shows(window, "settings-dialog"));
        keys(window, &["escape"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "settings-dialog"));
        window.dispatch_action(ShowSettings.boxed_clone(), cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(
            window.find(page(0)).selected(),
            Some(true),
            "it opens on Appearance again"
        );
        window.click("settings-done", cx);
    });
    act(cx, window, |window, _| {
        assert!(!shows(window, "settings-dialog"))
    });
    assert_eq!(settings_file(&dir), "", "looking writes nothing");
}

#[gpui_kit::test]
async fn the_theme_changes_every_window_and_is_written(cx: &mut TestAppContext) {
    let dir = empty_dir();
    let window = open_with(cx, &dir, |cx| cx.set_global(Pinned(None)));
    let other = open_window(cx);
    open_settings(cx, window).await;
    let is_dark = |cx: &mut TestAppContext| cx.update(|cx| cx.theme().is_dark());
    assert!(!is_dark(cx), "the test platform is light");
    act(cx, window, |window, cx| {
        assert_eq!(window.find("theme-system").selected(), Some(true));
        assert_eq!(
            label(window, "theme-hint"),
            if cfg!(target_os = "linux") {
                "System follows the light or dark style of the desktop."
            } else {
                "System follows the macOS appearance."
            }
        );
        window.click("theme-dark", cx);
    });
    assert!(is_dark(cx));
    act(cx, other, |window, _| {
        assert!(
            window.try_find("sidebar").is_some(),
            "the other window draws"
        );
    });
    act(cx, window, |window, _| {
        assert_eq!(window.find("theme-dark").selected(), Some(true));
    });
    assert!(settings_file(&dir).contains("theme = \"dark\""));
    act(cx, window, |window, cx| window.click("theme-light", cx));
    assert!(!is_dark(cx));
    assert!(settings_file(&dir).contains("theme = \"light\""));

    // macOS turning dark moves the app only on System.
    cx.update(|cx| {
        cx.update_window(window, |_, window, cx| theme::follow_appearance(window, cx))
            .unwrap();
    });
    assert!(!is_dark(cx));
    act(cx, window, |window, cx| window.click("theme-system", cx));
    assert!(settings_file(&dir).contains("theme = \"system\""));
    act(cx, window, |window, cx| keys(window, &["enter"], cx));
    act(cx, window, |window, _| {
        assert!(!shows(window, "settings-dialog"), "Enter is Done")
    });

    // The next start reads it back.
    let again = AppSettings::open(&dir);
    assert_eq!(again.settings.theme, settings::Theme::System);
}

#[gpui_kit::test]
async fn qd_appearance_pins_the_theme(cx: &mut TestAppContext) {
    let dir = empty_dir();
    let window = open_with(cx, &dir, |cx| cx.set_global(Pinned(Some(ThemeMode::Dark))));
    assert!(cx.update(|cx| cx.theme().is_dark()));
    open_settings(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "theme-hint"),
            "QD_APPEARANCE=dark pins the theme while it is set."
        );
        window.click("theme-light", cx);
    });
    assert!(cx.update(|cx| cx.theme().is_dark()), "the buttons are off");
    assert_eq!(settings_file(&dir), "");
}

/// Code text follows the size, the rest of the app keeps 13.
#[gpui_kit::test]
async fn size_15_grows_the_code_and_nothing_else(cx: &mut TestAppContext) {
    let dir = empty_dir();
    let file = sqlite_file("settings.sqlite");
    let url = format!("sqlite://{}", file.display());
    let saved = store(&[("scratch", url.as_str())]);
    cx.update(|cx| cx.set_global(AppSettings::open(&dir)));
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        window.click("editor-area", cx);
        type_text(window, "select 1 as n", cx);
    });
    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
    run_ended(cx, window).await;
    let grid_row = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            // The cell stops at the row's 1 px line.
            size_of(window, cell(0, 1)).1 + 1.
        })
        .unwrap()
    };
    let editor_line = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let editor = main_window(window, cx)
                .read(cx)
                .active_editor(cx)
                .expect("the tab has an editor");
            editor.read(cx).line_height().map(f32::from)
        })
        .unwrap()
    };
    assert_eq!(grid_row(cx), 22.);
    assert_eq!(editor_line(cx), Some(20.));

    open_settings(cx, window).await;
    act(cx, window, |window, cx| {
        show_page(window, 1, cx);
        assert_eq!(label(window, "size-picker"), "13");
        assert_eq!(size_of(window, ("preview-line", 0usize)).1, 20.);
        assert_eq!(size_of(window, ("preview-row", 0usize)).1, 22.);
        window.click("size-picker", cx);
        window.render_frame(cx);
        let sizes: Vec<_> = (11..=18usize)
            .map(|size| label(window, ("size-option", size)))
            .collect();
        assert_eq!(sizes, ["11", "12", "13", "14", "15", "16", "17", "18"]);
        assert_eq!(window.find(("size-option", 13usize)).selected(), Some(true));
        window.click(("size-option", 15usize), cx);
        window.render_frame(cx);
        assert!(!shows(window, "size-menu"));
        assert_eq!(label(window, "size-picker"), "15");
        assert_eq!(size_of(window, ("preview-line", 0usize)).1, 22.);
        assert_eq!(size_of(window, ("preview-row", 0usize)).1, 24.);
        assert_eq!(size_of(window, "settings-done").1, 28., "buttons keep 28");
        assert_eq!(
            size_of(window, page(0)).1,
            24.,
            "rows of the page list keep 24"
        );
    });
    cx.update(|cx| {
        assert_eq!(f32::from(cx.theme().mono_font_size), 15.);
        assert_eq!(f32::from(cx.theme().font_size), 13., "UI text keeps 13");
        assert_eq!(
            (
                theme::code_text(cx),
                theme::code_text_sm(cx),
                theme::editor_line(cx),
                theme::grid_row(cx)
            ),
            (15., 14., 22., 24.)
        );
    });
    assert!(settings_file(&dir).contains("size = 15"));
    act(cx, window, |window, cx| window.click("settings-done", cx));
    assert_eq!(grid_row(cx), 24.);
    assert_eq!(editor_line(cx), Some(22.));
}

fn font_options(window: &Window) -> Vec<String> {
    (0..20usize)
        .map_while(|ix| {
            window
                .try_find(("font-option", ix))
                .and_then(|found| found.label().map(str::to_owned))
        })
        .collect()
}

#[gpui_kit::test]
async fn the_font_list_is_fixed_and_starts_on_jetbrains_mono(cx: &mut TestAppContext) {
    let dir = empty_dir();
    let window = open_with(cx, &dir, |_| {});
    cx.update(|cx| {
        assert_eq!(settings::get(cx).font, "JetBrains Mono");
        assert_eq!(
            theme::code_font(cx).as_ref(),
            "JetBrains Mono NL",
            "the cut without ligatures"
        );
    });
    open_settings(cx, window).await;
    let named: Vec<&str> = fonts::CHOICES.iter().map(|choice| choice.name).collect();
    act(cx, window, |window, cx| {
        show_page(window, 1, cx);
        assert_eq!(label(window, "font-picker"), "JetBrains Mono");
        assert_eq!(label(window, "font-hint"), "The same fonts on every Mac.");
        window.click("font-picker", cx);
        window.render_frame(cx);
        assert!(shows(window, "font-menu"));
        assert!(!shows(window, "font-search"), "nine fonts need no search");
        assert_eq!(font_options(window), named);
        #[cfg(target_os = "macos")]
        assert_eq!(
            named,
            [
                "Cascadia Mono",
                "Fira Mono",
                "IBM Plex Mono",
                "JetBrains Mono",
                "Menlo",
                "Mona Sans Mono",
                "Monaco",
                "PT Mono",
                "Source Code Pro"
            ]
        );
        let default = named.iter().position(|name| *name == "JetBrains Mono");
        let checked: Vec<_> = (0..named.len())
            .filter(|ix| window.find(("font-option", *ix)).selected() == Some(true))
            .collect();
        assert_eq!(checked, Vec::from_iter(default));
        let menu = window.find("font-menu").bounds();
        let last = window.find(("font-option", named.len() - 1)).bounds();
        assert!(last.bottom() <= menu.bottom(), "every font shows at once");
        window.click(("font-option", 2usize), cx);
        window.render_frame(cx);
        assert!(!shows(window, "font-menu"));
        assert_eq!(label(window, "font-picker"), "IBM Plex Mono");
    });
    cx.update(|cx| {
        assert_eq!(cx.theme().mono_font_family.as_ref(), "IBM Plex Mono");
        assert_eq!(theme::code_font(cx).as_ref(), "IBM Plex Mono");
    });
    assert!(settings_file(&dir).contains("font = \"IBM Plex Mono\""));

    act(cx, window, |window, cx| {
        window.click("font-picker", cx);
        window.render_frame(cx);
        keys(window, &["enter"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "font-menu"), "Enter closes the menu");
        assert!(shows(window, "settings-dialog"), "and keeps Settings");
        assert_eq!(label(window, "font-picker"), "IBM Plex Mono");
        window.click("font-picker", cx);
        window.render_frame(cx);
        keys(window, &["escape"], cx);
    });
    act(cx, window, |window, _| {
        assert!(!shows(window, "font-menu"));
        assert!(shows(window, "settings-dialog"), "Esc closes the menu only");
    });
}

#[gpui_kit::test]
async fn a_font_off_the_list_falls_back_to_jetbrains_mono(cx: &mut TestAppContext) {
    let dir = empty_dir();
    std::fs::write(
        dir.join(settings::FILE_NAME),
        "[editor]\nfont = \"Fira Code\"\nsize = 14\n",
    )
    .unwrap();
    let window = open_with(cx, &dir, |_| {});
    cx.update(|cx| {
        assert_eq!(settings::get(cx).font, "JetBrains Mono");
        assert_eq!(theme::code_font(cx).as_ref(), "JetBrains Mono NL");
        assert_eq!(theme::code_text(cx), 14., "the size still holds");
    });
    open_settings(cx, window).await;
    act(cx, window, |window, cx| {
        show_page(window, 1, cx);
        assert_eq!(label(window, "font-picker"), "JetBrains Mono");
        window.click("size-picker", cx);
        window.render_frame(cx);
        window.click(("size-option", 12usize), cx);
    });
    let text = settings_file(&dir);
    assert!(text.contains("font = \"JetBrains Mono\""), "{text}");
    assert!(text.contains("size = 12"), "{text}");
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
async fn menlo_stays_for_who_chose_it(cx: &mut TestAppContext) {
    let dir = empty_dir();
    std::fs::write(
        dir.join(settings::FILE_NAME),
        "[editor]\nfont = \"Menlo\"\n",
    )
    .unwrap();
    let window = open_with(cx, &dir, |_| {});
    cx.update(|cx| {
        assert_eq!(settings::get(cx).font, "Menlo");
        // gpui-component checks the platform's default against the fonts of the machine, and
        // the headless text system has none.
        assert_ne!(theme::code_font(cx).as_ref(), "JetBrains Mono NL");
    });
    open_settings(cx, window).await;
    act(cx, window, |window, cx| {
        show_page(window, 1, cx);
        assert_eq!(label(window, "font-picker"), "Menlo");
    });
}

fn ui_font_options(window: &Window) -> Vec<String> {
    (0..20usize)
        .map_while(|ix| {
            window
                .try_find(("ui-font-option", ix))
                .and_then(|found| found.label().map(str::to_owned))
        })
        .collect()
}

fn ui_font(cx: &mut TestAppContext) -> String {
    cx.update(|cx| cx.theme().font_family.to_string())
}

/// The Font of Appearance changes the interface of every window and leaves code text alone.
#[gpui_kit::test]
async fn the_interface_font_starts_on_system_and_changes_the_whole_app(cx: &mut TestAppContext) {
    let dir = empty_dir();
    let window = open_with(cx, &dir, |cx| cx.set_global(Pinned(None)));
    let other = open_window(cx);
    assert_eq!(cx.update(|cx| settings::get(cx).ui_font), "System");
    assert_eq!(ui_font(cx), ".SystemUIFont");
    open_settings(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "ui-font-picker"), "System");
        assert_eq!(
            label(window, "ui-font-hint"),
            "For menus, buttons and lists. SQL and results use the Editor font."
        );
        assert_eq!(size_of(window, "ui-font-picker"), (280., 28.));
        window.click("ui-font-picker", cx);
        window.render_frame(cx);
        assert!(shows(window, "ui-font-menu"));
        assert_eq!(
            ui_font_options(window),
            ["System", "Geist", "IBM Plex Sans", "Inter", "Mona Sans"]
        );
        let checked: Vec<_> = (0..5usize)
            .filter(|ix| window.find(("ui-font-option", *ix)).selected() == Some(true))
            .collect();
        assert_eq!(checked, [0]);
        let (width, height) = size_of(window, ("ui-font-option", 4usize));
        assert!(width >= 24. && height == 24., "{width} x {height}");
        window.click(("ui-font-option", 3usize), cx);
        window.render_frame(cx);
        assert!(!shows(window, "ui-font-menu"));
        assert_eq!(label(window, "ui-font-picker"), "Inter");
    });
    assert_eq!(ui_font(cx), "Inter");
    cx.update(|cx| {
        assert_eq!(
            theme::code_font(cx).as_ref(),
            "JetBrains Mono NL",
            "code keeps its font"
        );
    });
    act(cx, other, |window, _| {
        assert!(
            window.try_find("sidebar").is_some(),
            "the other window draws"
        );
    });
    let text = settings_file(&dir);
    assert!(
        text.starts_with("[appearance]\ntheme = \"system\"\nfont = \"Inter\"\n"),
        "{text}"
    );
    assert!(
        text.contains("[editor]\nfont = \"JetBrains Mono\""),
        "{text}"
    );

    // Each theme carries the font, so a change of theme keeps it.
    act(cx, window, |window, cx| window.click("theme-dark", cx));
    assert!(cx.update(|cx| cx.theme().is_dark()));
    assert_eq!(ui_font(cx), "Inter");
    act(cx, window, |window, cx| window.click("theme-light", cx));
    assert_eq!(ui_font(cx), "Inter");

    act(cx, window, |window, cx| {
        window.click("ui-font-picker", cx);
        window.render_frame(cx);
        keys(window, &["escape"], cx);
    });
    act(cx, window, |window, cx| {
        assert!(!shows(window, "ui-font-menu"));
        assert!(shows(window, "settings-dialog"), "Esc closes the menu only");
        window.click("ui-font-picker", cx);
        window.render_frame(cx);
        window.click(("ui-font-option", 0usize), cx);
    });
    assert_eq!(
        ui_font(cx),
        ".SystemUIFont",
        "System again is the system font"
    );
    assert!(settings_file(&dir).contains("font = \"System\""));
    assert_eq!(AppSettings::open(&dir).settings.ui_font, "System");
}

#[gpui_kit::test]
async fn an_interface_font_off_the_list_falls_back_to_system(cx: &mut TestAppContext) {
    let dir = empty_dir();
    std::fs::write(
        dir.join(settings::FILE_NAME),
        "[appearance]\ntheme = \"dark\"\nfont = \"Helvetica\"\n\n[editor]\nfont = \"Inter\"\n",
    )
    .unwrap();
    let window = open_with(cx, &dir, |cx| cx.set_global(Pinned(None)));
    cx.update(|cx| {
        let settings = settings::get(cx);
        assert_eq!(settings.ui_font, "System");
        assert_eq!(settings.font, "JetBrains Mono", "Inter is not a code font");
        assert!(cx.theme().is_dark(), "the good value holds");
    });
    assert_eq!(ui_font(cx), ".SystemUIFont");
    open_settings(cx, window).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "ui-font-picker"), "System");
        window.click("ui-font-picker", cx);
        window.render_frame(cx);
        window.click(("ui-font-option", 1usize), cx);
    });
    assert_eq!(ui_font(cx), "Geist");
    let text = settings_file(&dir);
    assert!(
        text.starts_with("[appearance]\ntheme = \"dark\"\nfont = \"Geist\"\n"),
        "{text}"
    );
    assert!(
        text.contains("[editor]\nfont = \"JetBrains Mono\""),
        "{text}"
    );
}

#[gpui_kit::test]
async fn a_broken_file_opens_on_the_defaults_and_is_mended(cx: &mut TestAppContext) {
    let dir = empty_dir();
    std::fs::write(
        dir.join(settings::FILE_NAME),
        "# mine\n[appearance]\ntheme = \"sepia\"\n\n[editor]\nsize = 40\nfont = \"Source Code Pro\"\n",
    )
    .unwrap();
    let window = open_with(cx, &dir, |cx| cx.set_global(Pinned(None)));
    cx.update(|cx| {
        let settings = settings::get(cx);
        assert_eq!(settings.theme, settings::Theme::System);
        assert_eq!(settings.size, 13);
        assert_eq!(
            settings.font, "Source Code Pro",
            "a good value next to bad ones holds"
        );
        assert_eq!(theme::code_font(cx).as_ref(), "Source Code Pro");
    });
    open_settings(cx, window).await;
    act(cx, window, |window, cx| {
        show_page(window, 1, cx);
        window.click("size-picker", cx);
        window.render_frame(cx);
        window.click(("size-option", 12usize), cx);
    });
    let text = settings_file(&dir);
    assert!(text.starts_with("# mine\n"), "{text}");
    assert!(text.contains("size = 12"), "{text}");
    assert!(text.contains("theme = \"system\""), "{text}");
    assert!(text.contains("font = \"Source Code Pro\""), "{text}");

    // Garbage is the defaults too, and the first change writes a whole file over it.
    let dir = empty_dir();
    std::fs::write(dir.join(settings::FILE_NAME), "[editor\n size = ").unwrap();
    let loaded = AppSettings::open(&dir);
    assert_eq!(loaded.settings, settings::Settings::default());
}

#[gpui_kit::test]
async fn a_file_that_cannot_be_written_says_so(cx: &mut TestAppContext) {
    let file = empty_dir().join("not-a-dir");
    std::fs::write(&file, "").unwrap();
    let window = open_with(cx, &file, |cx| cx.set_global(Pinned(None)));
    open_settings(cx, window).await;
    act(cx, window, |window, cx| window.click("theme-dark", cx));
    act(cx, window, |window, _| {
        assert!(
            label(window, "settings-message").starts_with("Could not save the settings: "),
            "{}",
            label(window, "settings-message")
        );
    });
    assert!(
        cx.update(|cx| cx.theme().is_dark()),
        "the change holds for this run"
    );
}

fn shortcut_rows(window: &Window) -> Vec<(String, String)> {
    (0..SHORTCUTS.len())
        .filter_map(|ix| window.try_find(("shortcut", ix)))
        .map(|found| {
            (
                found.label().unwrap_or_default().to_owned(),
                found.description().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

#[gpui_kit::test]
async fn every_key_of_the_app_is_on_the_page(cx: &mut TestAppContext) {
    let window = open_with(cx, &empty_dir(), |_| {});
    open_settings(cx, window).await;
    act(cx, window, |window, cx| {
        show_page(window, 2, cx);
        assert_eq!(
            label(window, "keys-search"),
            "Search commands or keys",
            "the search starts empty"
        );
        let rows = shortcut_rows(window);
        assert_eq!(rows.len(), SHORTCUTS.len());
        let groups: Vec<_> = (0..9usize)
            .map(|ix| label(window, ("shortcut-group", ix)))
            .collect();
        assert_eq!(
            groups,
            [
                "General",
                "Tabs",
                "Editor",
                "Results",
                "Visual",
                "Schema Tree",
                "History",
                "Dialogs",
                "Lists and Menus"
            ]
        );
        let row = |name: &str| {
            rows.iter()
                .find(|(shown, _)| shown == name)
                .map(|(_, keys)| keys.as_str())
                .unwrap_or_else(|| panic!("no row {name}"))
        };
        assert_eq!(row("New Connection…"), shown_key("cmd-n"));
        assert_eq!(row("Settings…"), shown_key("cmd-,"));
        assert_eq!(
            row("Next Tab"),
            format!("{} or {}", shown_key("ctrl-tab"), shown_key("shift-cmd-]"))
        );
        assert_eq!(
            row("Previous Tab"),
            format!(
                "{} or {}",
                shown_key("ctrl-shift-tab"),
                shown_key("shift-cmd-[")
            )
        );
        assert_eq!(row("Hide Results"), shown_key("cmd-j"));
        assert_eq!(row("Maximize Results"), shown_key("shift-cmd-j"));
        assert_eq!(
            row("Go to Tab 1–8"),
            format!("{} to {}", shown_key("cmd-1"), shown_key("cmd-8"))
        );
        assert_eq!(row("Run Script"), shown_key("shift-cmd-enter"));
        assert_eq!(
            row("Show Suggestions"),
            format!("{} or {}", shown_key("cmd-i"), shown_key("ctrl-space"))
        );
        assert_eq!(row("Format SQL"), shown_key("alt-shift-f"));
        assert_eq!(row("Default Button"), shown_key("enter"));
        assert_eq!(row("Cancel"), shown_key("cmd-."));
        assert_eq!(
            row("Save to File…"),
            shown_key("shift-cmd-s"),
            "a copy of a query in a file"
        );
        // The keys of the menu bar.
        assert_eq!(row("Hide Sidebar"), shown_key("ctrl-cmd-s"));
        assert_eq!(row("Refresh"), shown_key("cmd-r"));
        if cfg!(target_os = "linux") {
            assert!(
                !rows
                    .iter()
                    .any(|(name, _)| name.starts_with("Hide querydo") || name == "Hide Others"),
                "no Hide on a Linux desktop"
            );
        } else {
            assert_eq!(row("Hide querydo"), shown_key("cmd-h"));
            assert_eq!(row("Hide Others"), shown_key("alt-cmd-h"));
        }
        assert_eq!(row("Minimize"), shown_key("cmd-m"));
        assert_eq!(
            row("Zoom In"),
            format!("{} or {}", shown_key("cmd-="), shown_key("cmd-+"))
        );
        assert_eq!(row("Zoom Out"), shown_key("cmd--"));
        assert_eq!(
            row("Remove Table, Join or Row"),
            format!("{} or {}", shown_key("backspace"), shown_key("delete"))
        );
        assert_eq!(
            row("Edit Short Name, Join or Cell, Open Subquery"),
            shown_key("enter")
        );
        assert_eq!(row("Back to Outer Canvas"), shown_key("cmd-["));
        assert_eq!(row("Next Cell"), shown_key("tab"));
        assert_eq!(row("Previous Cell"), shown_key("shift-tab"));
    });

    // Every key the app binds is a row of the table, and every row's key is bound: one table.
    cx.update(|cx| {
        let ours = ["querydo::", "dialog::", "history::", "tree::", "controls::"];
        let labels: Vec<String> = qd_desktop::menu_bar::key_labels()
            .iter()
            .map(|label| format!("{:?}", label.keystrokes()))
            .collect();
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        let bound: Vec<(String, String)> = keymap
            .bindings()
            .filter(|binding| {
                // The zoom keys of the canvas work on the map of Visualize too.
                let canvas = binding.predicate().is_some_and(|context| {
                    context.to_string().contains(qd_desktop::visual::CONTEXT)
                });
                (canvas
                    || ours
                        .iter()
                        .any(|ns| binding.action().name().starts_with(ns)))
                    && !labels.contains(&format!("{:?}", binding.keystrokes()))
            })
            .map(|binding| {
                (
                    format!("{:?}", binding.keystrokes()),
                    binding.action().name().to_owned(),
                )
            })
            .collect();
        let listed: Vec<String> = SHORTCUTS
            .iter()
            .flat_map(|shortcut| shortcut.keys())
            .map(|key| {
                let key: &'static str = String::leak(common::key(key));
                format!(
                    "{:?}",
                    KeyBinding::new(key, gpui_kit::NoAction, None).keystrokes()
                )
            })
            .collect();
        for (keys, action) in &bound {
            assert!(
                listed.contains(keys),
                "{action} on {keys} is not on the page"
            );
        }
        assert_eq!(
            bound.len(),
            shortcuts::bindings().len(),
            "every bound row is in the keymap"
        );
    });
}

#[gpui_kit::test]
async fn the_key_search_takes_names_words_and_signs(cx: &mut TestAppContext) {
    let window = open_with(cx, &empty_dir(), |_| {});
    open_settings(cx, window).await;
    let names = |window: &Window| -> Vec<String> {
        shortcut_rows(window)
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    };
    act(cx, window, |window, cx| {
        show_page(window, 2, cx);
        window.click("keys-search", cx);
        type_text(window, "shift enter", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(names(window), ["Run Script"]);
        assert_eq!(label(window, ("shortcut-group", 2usize)), "Editor");
        assert!(window.try_find(("shortcut-group", 0usize)).is_none());
        keys(window, &["cmd-a", "backspace"], cx);
        let typed = if cfg!(target_os = "linux") {
            "ctrl backspace"
        } else {
            "⌘⌫"
        };
        type_text(window, typed, cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(names(window), ["Delete Row, Restore Row", "Delete"]);
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "format", cx);
    });
    act(cx, window, |window, cx| {
        assert_eq!(names(window), ["Format SQL"]);
        keys(window, &["cmd-a", "backspace"], cx);
        type_text(window, "no such command", cx);
    });
    act(cx, window, |window, cx| {
        assert!(names(window).is_empty());
        assert_eq!(label(window, "no-shortcuts"), "No shortcuts match.");
        keys(window, &["cmd-a", "backspace"], cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(names(window).len(), SHORTCUTS.len());
        assert!(window.try_find("no-shortcuts").is_none());
    });
}

/// In the smallest window Done stays in sight on every page, and each page scrolls to its end.
#[gpui_kit::test]
async fn it_fits_the_smallest_window(cx: &mut TestAppContext) {
    let dir = empty_dir();
    let window = open_with(cx, &dir, |_| {});
    open_settings(cx, window).await;
    for ix in 0..PAGES.len() {
        act(cx, window, |window, cx| show_page(window, ix, cx));
        settle(cx, window, "the page", |window, _| {
            ix < 3 || window.try_find(("environment", 2usize)).is_some()
        })
        .await;
        at_each_size(cx, window, |window, cx| {
            fits(window, "settings-dialog", &["settings-done"]);
            for page in 0..PAGES.len() {
                holds(window, "settings-body", self::page(page));
            }
            match ix {
                0 => scrolls(
                    window,
                    "settings-page-body",
                    "theme-light",
                    "ui-font-hint",
                    cx,
                ),
                1 => scrolls(
                    window,
                    "settings-page-body",
                    "font-picker",
                    ("preview-line", 2usize),
                    cx,
                ),
                2 => {
                    holds(window, "settings-body", "keys-search");
                    let last = SHORTCUTS
                        .iter()
                        .rposition(|shortcut| shortcut.group == Group::Lists)
                        .unwrap();
                    wheel(window, "shortcut-list", true, cx);
                    holds(window, "shortcut-list", ("shortcut", last));
                }
                _ => {
                    for id in ["add-environment", "remove-environment"] {
                        holds(window, "settings-body", id);
                    }
                    wheel(window, "environment-editor", true, cx);
                    let editor = window.find("environment-editor").bounds();
                    let last = window.find("timeout-rollback").bounds();
                    assert!(last.bottom() <= editor.bottom(), "{last:?} in {editor:?}");
                }
            }
        });
    }
}

/// With many environments the list scrolls, its two buttons stay, and a new environment comes into
/// sight.
#[gpui_kit::test]
async fn many_environments_scroll_in_a_low_window(cx: &mut TestAppContext) {
    const LAST: usize = 23;
    let dir = empty_dir();
    let window = open_with(cx, &dir, |_| {});
    cx.simulate_window_resize(window, size(px(720.), px(420.)));
    open_settings(cx, window).await;
    act(cx, window, |window, cx| show_page(window, 3, cx));
    settle(cx, window, "the environments", |window, _| {
        window.try_find(("environment", 2usize)).is_some()
    })
    .await;
    for ix in 3..=LAST {
        act(cx, window, |window, cx| window.click("add-environment", cx));
        act(cx, window, |window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find(("environment", ix)).selected(), Some(true));
            holds(window, "environment-list", ("environment", ix));
        });
    }
    at_each_size(cx, window, |window, cx| {
        fits(window, "settings-dialog", &["settings-done"]);
        for id in ["add-environment", "remove-environment"] {
            holds(window, "settings-body", id);
        }
        for (down, ix) in [(true, LAST), (false, 0)] {
            wheel(window, "environment-list", down, cx);
            holds(window, "environment-list", ("environment", ix));
        }
    });
}

fn shown_page(window: &Window) -> Option<usize> {
    (0..PAGES.len()).find(|ix| window.find(page(*ix)).selected() == Some(true))
}

fn chosen_environment(window: &Window) -> Option<usize> {
    (0..3usize).find(|ix| window.find(("environment", *ix)).selected() == Some(true))
}

async fn environments_read(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the environments", |window, _| {
        window.try_find(("environment", 2usize)).is_some()
    })
    .await;
}

/// After a click on another row of either list the keys go on from it; Enter is still Done.
#[gpui_kit::test]
async fn the_keys_go_on_from_the_row_clicked(cx: &mut TestAppContext) {
    let window = open_with(cx, &empty_dir(), |_| {});
    open_settings(cx, window).await;
    act(cx, window, |window, cx| {
        show_page(window, 1, cx);
        for (key, at) in [("down", 2), ("up", 1), ("a", 0), ("end", 3)] {
            keys(window, &[key], cx);
            assert_eq!(shown_page(window), Some(at), "after {key}");
        }
    });
    environments_read(cx, window).await;
    act(cx, window, |window, cx| {
        window.click(("environment", 1usize), cx);
        window.render_frame(cx);
        for (key, at) in [("down", 2), ("home", 0), ("s", 1)] {
            keys(window, &[key], cx);
            assert_eq!(chosen_environment(window), Some(at), "after {key}");
        }
        assert_eq!(shown_page(window), Some(3), "the pages stay");
        assert_eq!(window.find("environment-name").value(), Some("Staging"));
        keys(window, &["enter"], cx);
    });
    settle(cx, window, "Done", |window, _| {
        !shows(window, "settings-dialog")
    })
    .await;
}

/// Tab stops at the list of pages, then at the list of environments.
#[gpui_kit::test]
async fn tab_reaches_both_lists(cx: &mut TestAppContext) {
    let window = open_with(cx, &empty_dir(), |_| {});
    open_settings(cx, window).await;
    act(cx, window, |window, cx| {
        keys(window, &["tab", "end"], cx);
        assert_eq!(shown_page(window), Some(3));
    });
    environments_read(cx, window).await;
    act(cx, window, |window, cx| {
        keys(window, &["tab", "down"], cx);
        assert_eq!(chosen_environment(window), Some(1));
        assert_eq!(shown_page(window), Some(3));
        keys(window, &["shift-tab", "home"], cx);
        assert_eq!(shown_page(window), Some(0));
    });
}

/// The focus ring is 4 px around a list: it has that room inside the dialog and beside the page.
#[gpui_kit::test]
async fn the_rings_of_the_lists_stay_in_the_dialog(cx: &mut TestAppContext) {
    let window = open_with(cx, &empty_dir(), |_| {});
    open_settings(cx, window).await;
    act(cx, window, |window, cx| show_page(window, 3, cx));
    environments_read(cx, window).await;
    at_each_size(cx, window, |window, _| {
        let dialog = window.find("settings-dialog").bounds();
        let body = window.find("settings-body").bounds();
        let page = window.find("settings-content").bounds();
        let pages = window.find("settings-nav").bounds();
        let environments = window.find("environment-list").bounds();
        assert!(pages.left() - dialog.left() >= px(4.), "{pages:?}");
        assert!(page.left() - pages.right() >= px(4.), "{pages:?}");
        assert!(environments.left() - page.left() >= px(4.));
        for list in [pages, environments] {
            assert!(list.top() - body.top() >= px(4.), "{list:?}");
            assert!(body.bottom() - list.bottom() >= px(4.), "{list:?}");
        }
    });
}

/// In a narrow window the two times go under their words, which are never cut inside a word; a
/// wider one has them on one line.
#[gpui_kit::test]
async fn the_words_of_the_timeouts_stay_whole(cx: &mut TestAppContext) {
    let window = open_with(cx, &empty_dir(), |_| {});
    open_settings(cx, window).await;
    act(cx, window, |window, cx| show_page(window, 3, cx));
    environments_read(cx, window).await;
    at_each_size(cx, window, |window, _| {
        for id in ["timeout-close", "timeout-rollback"] {
            let words = window.find((id, 0usize)).bounds();
            let time = window.find(id).bounds();
            assert!(words.size.width >= px(96.), "{id}: {words:?}");
            let under = time.top() >= words.bottom();
            assert_eq!(under, !roomy(window), "{id}: {time:?}, {words:?}");
        }
    });
}

#[gpui_kit::test]
async fn a_bad_field_keeps_the_environments_page(cx: &mut TestAppContext) {
    let window = open_with(cx, &empty_dir(), |_| {});
    open_settings(cx, window).await;
    act(cx, window, |window, cx| show_page(window, 3, cx));
    settle(cx, window, "the environments", |window, _| {
        window.try_find(("environment", 0usize)).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        assert_eq!(
            size_of(window, "environment-editor").0,
            518.,
            "880 less the dialog's two borders, the page list and the environment list"
        );
        fill(window, "environment-label", "TOOLONG99", cx);
        window.click(page(0), cx);
        window.render_frame(cx);
        assert_eq!(window.find(page(3)).selected(), Some(true), "it stays");
        assert_eq!(
            label(window, "environment-label-problem"),
            "The environment label must be at most 8 characters long."
        );
        fill(window, "environment-label", "PROD", cx);
    });
    act(cx, window, |window, cx| {
        window.click(page(1), cx);
        window.render_frame(cx);
        assert_eq!(window.find(page(1)).selected(), Some(true));
    });
}
