//! The two Font lists of Settings, fixed so they are the same on every Mac. Editor: nine monospace
//! fonts for code, seven of them carried by the app. Appearance: the system font and four carried
//! fonts for the rest of the interface.

use std::borrow::Cow;
use std::time::Instant;

use gpui_kit::App;

pub struct Choice {
    /// As the menu and `settings.toml` name it.
    pub name: &'static str,
    /// As its font files name it.
    pub family: &'static str,
    /// Empty for the fonts of macOS.
    files: &'static [&'static [u8]],
}

macro_rules! files {
    ($($path:literal),+ $(,)?) => {
        &[$(include_bytes!(concat!("../assets/fonts/", $path))),+]
    };
}

pub const DEFAULT: &str = "JetBrains Mono";

/// In name order. Menlo and Monaco come with macOS, and their license keeps them there.
/// Both lists are statics: a const puts its font files into the binary again at each use.
pub static CHOICES: &[Choice] = &[
    Choice {
        name: "Cascadia Mono",
        family: "Cascadia Mono",
        files: files!(
            "cascadia-mono/CascadiaMono[wght].ttf",
            "cascadia-mono/CascadiaMono-Italic[wght].ttf",
        ),
    },
    Choice {
        name: "Fira Mono",
        family: "Fira Mono",
        files: files!(
            "fira-mono/FiraMono-Regular.ttf",
            "fira-mono/FiraMono-Bold.ttf"
        ),
    },
    Choice {
        name: "IBM Plex Mono",
        family: "IBM Plex Mono",
        files: files!(
            "ibm-plex-mono/IBMPlexMono-Regular.ttf",
            "ibm-plex-mono/IBMPlexMono-Bold.ttf",
            "ibm-plex-mono/IBMPlexMono-Italic.ttf",
        ),
    },
    // The cut without ligatures, which would draw `<>` or `->` as one sign.
    Choice {
        name: "JetBrains Mono",
        family: "JetBrains Mono NL",
        files: files!(
            "jetbrains-mono/JetBrainsMonoNL-Regular.ttf",
            "jetbrains-mono/JetBrainsMonoNL-Bold.ttf",
            "jetbrains-mono/JetBrainsMonoNL-Italic.ttf",
        ),
    },
    #[cfg(target_os = "macos")]
    Choice {
        name: "Menlo",
        family: "Menlo",
        files: &[],
    },
    Choice {
        name: "Mona Sans Mono",
        family: "Mona Sans Mono",
        files: files!(
            "mona-sans-mono/MonaSansMono-Regular.ttf",
            "mona-sans-mono/MonaSansMono-Bold.ttf",
        ),
    },
    #[cfg(target_os = "macos")]
    Choice {
        name: "Monaco",
        family: "Monaco",
        files: &[],
    },
    // Added fonts hide an installed family of the same name, and the PT Mono of macOS has a
    // bold the free one lacks.
    Choice {
        name: "PT Mono",
        family: "PT Mono",
        #[cfg(target_os = "macos")]
        files: &[],
        #[cfg(not(target_os = "macos"))]
        files: files!("pt-mono/PTM55FT.ttf"),
    },
    Choice {
        name: "Source Code Pro",
        family: "Source Code Pro",
        files: files!(
            "source-code-pro/SourceCodePro-Regular.ttf",
            "source-code-pro/SourceCodePro-Bold.ttf",
            "source-code-pro/SourceCodePro-It.ttf",
        ),
    },
];

pub fn choice(name: &str) -> Option<&'static Choice> {
    CHOICES.iter().find(|choice| choice.name == name)
}

pub const UI_DEFAULT: &str = "System";

/// The system font first, then in name order. A UI font needs the four weights the app draws with:
/// GPUI reads one weight of a variable font, so each comes as four files.
pub static UI_CHOICES: &[Choice] = &[
    Choice {
        name: UI_DEFAULT,
        family: ".SystemUIFont",
        files: &[],
    },
    Choice {
        name: "Geist",
        family: "Geist",
        files: files!(
            "geist/Geist-Regular.ttf",
            "geist/Geist-Medium.ttf",
            "geist/Geist-SemiBold.ttf",
            "geist/Geist-Bold.ttf",
        ),
    },
    Choice {
        name: "IBM Plex Sans",
        family: "IBM Plex Sans",
        files: files!(
            "ibm-plex-sans/IBMPlexSans-Regular.ttf",
            "ibm-plex-sans/IBMPlexSans-Medium.ttf",
            "ibm-plex-sans/IBMPlexSans-SemiBold.ttf",
            "ibm-plex-sans/IBMPlexSans-Bold.ttf",
        ),
    },
    Choice {
        name: "Inter",
        family: "Inter",
        files: files!(
            "inter/Inter-Regular.ttf",
            "inter/Inter-Medium.ttf",
            "inter/Inter-SemiBold.ttf",
            "inter/Inter-Bold.ttf",
        ),
    },
    Choice {
        name: "Mona Sans",
        family: "Mona Sans",
        files: files!(
            "mona-sans/MonaSans-Regular.ttf",
            "mona-sans/MonaSans-Medium.ttf",
            "mona-sans/MonaSans-SemiBold.ttf",
            "mona-sans/MonaSans-Bold.ttf",
        ),
    },
];

pub fn ui_choice(name: &str) -> Option<&'static Choice> {
    UI_CHOICES.iter().find(|choice| choice.name == name)
}

/// Hands the carried fonts to the text system; once, before the first window.
pub fn load(cx: &mut App) {
    let started = Instant::now();
    let files: Vec<Cow<'static, [u8]>> = CHOICES
        .iter()
        .chain(UI_CHOICES)
        .flat_map(|choice| choice.files.iter().map(|file| Cow::Borrowed(*file)))
        .collect();
    let count = files.len();
    match cx.text_system().add_fonts(files) {
        Ok(()) => tracing::info!(files = count, took = ?started.elapsed(), "fonts loaded"),
        Err(error) => tracing::error!("cannot load the fonts of querydo: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    use ttf_parser::{Face, name_id};

    use super::{CHOICES, DEFAULT, UI_CHOICES, UI_DEFAULT, choice, ui_choice};

    /// The typographic family first: the files of a family share it, whatever their style.
    fn family(face: &Face) -> String {
        [name_id::TYPOGRAPHIC_FAMILY, name_id::FAMILY]
            .into_iter()
            .find_map(|id| {
                face.names()
                    .into_iter()
                    .find(|name| name.name_id == id && name.is_unicode())
                    .and_then(|name| name.to_string())
            })
            .expect("a family name")
    }

    fn check(name: &str, family_name: &str, file: &[u8]) -> (bool, bool) {
        let face = Face::parse(file, 0).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(family(&face), family_name, "{name}");
        // GPUI leaves out a face without `m`.
        let widths: BTreeSet<u16> = (b' '..=b'~')
            .map(|byte| {
                face.glyph_index(char::from(byte))
                    .and_then(|glyph| face.glyph_hor_advance(glyph))
                    .unwrap_or_else(|| panic!("{name}: no {:?}", char::from(byte)))
            })
            .collect();
        assert_eq!(widths.len(), 1, "{name} is not monospace: {widths:?}");
        (face.is_bold(), face.is_italic())
    }

    #[test]
    fn each_carried_file_is_its_family_and_monospace() {
        for choice in CHOICES.iter().filter(|choice| !choice.files.is_empty()) {
            let styles: Vec<_> = choice
                .files
                .iter()
                .map(|file| check(choice.name, choice.family, file))
                .collect();
            assert!(
                styles.contains(&(false, false)),
                "{}: a regular",
                choice.name
            );
        }
        let pt_mono = include_bytes!("../assets/fonts/pt-mono/PTM55FT.ttf");
        assert_eq!(check("PT Mono", "PT Mono", pt_mono), (false, false));
    }

    #[test]
    fn the_list_is_in_name_order_with_a_carried_default() {
        let names: Vec<_> = CHOICES.iter().map(|choice| choice.name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        let default = choice(DEFAULT).expect("the default is on the list");
        assert!(!default.files.is_empty(), "every machine has the default");
        let expected = if cfg!(target_os = "macos") { 9 } else { 7 };
        assert_eq!(CHOICES.len(), expected);
        assert!(choice("JetBrains Mono NL").is_none(), "names, not families");
    }

    /// Each accented letter of Vietnamese, which names of connections, tables and files may
    /// hold.
    fn vietnamese() -> impl Iterator<Item = char> {
        "ÀÁÂÃÈÉÊÌÍÒÓÔÕÙÚÝàáâãèéêìíòóôõùúý\u{102}\u{103}\u{110}\u{111}\u{128}\u{129}\u{168}\u{169}\u{1A0}\u{1A1}\u{1AF}\u{1B0}"
            .chars()
            .chain((0x1EA0..=0x1EF9).filter_map(char::from_u32))
    }

    #[test]
    fn each_interface_font_has_four_weights_and_vietnamese() {
        for choice in UI_CHOICES.iter().filter(|choice| !choice.files.is_empty()) {
            let mut weights = Vec::new();
            for file in choice.files {
                let face =
                    Face::parse(file, 0).unwrap_or_else(|error| panic!("{}: {error}", choice.name));
                assert_eq!(family(&face), choice.family, "{}", choice.name);
                assert!(!face.is_italic(), "{}", choice.name);
                for ch in (' '..='~').chain(vietnamese()) {
                    assert!(face.glyph_index(ch).is_some(), "{}: no {ch:?}", choice.name);
                }
                weights.push(face.weight().to_number());
            }
            assert_eq!(weights, [400, 500, 600, 700], "{}", choice.name);
        }
    }

    #[test]
    fn the_interface_list_starts_with_the_system_font() {
        let system = &UI_CHOICES[0];
        assert_eq!((system.name, system.family), (UI_DEFAULT, ".SystemUIFont"));
        assert!(system.files.is_empty(), "macOS has it");
        let names: Vec<_> = UI_CHOICES[1..].iter().map(|choice| choice.name).collect();
        assert_eq!(names, ["Geist", "IBM Plex Sans", "Inter", "Mona Sans"]);
        assert!(ui_choice(UI_DEFAULT).is_some());
        assert!(ui_choice(".SystemUIFont").is_none(), "names, not families");
        assert!(
            ui_choice(DEFAULT).is_none(),
            "code fonts are the other list"
        );
        assert!(choice("Inter").is_none());
    }

    #[test]
    fn every_font_folder_carries_its_license() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
        let mut folders = 0;
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if !path.is_dir() {
                continue;
            }
            folders += 1;
            let license = fs::read_dir(&path)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|file| {
                    let name = file.file_name().unwrap().to_string_lossy();
                    name.starts_with("OFL") || name.starts_with("LICENSE")
                })
                .unwrap_or_else(|| panic!("no license in {}", path.display()));
            let text = fs::read_to_string(&license).unwrap().to_uppercase();
            assert!(
                text.contains("SIL OPEN FONT LICENSE") && text.contains("VERSION 1.1"),
                "{}",
                license.display()
            );
        }
        assert_eq!(folders, 11);
    }

    /// `scripts/notices.sh` lists the fonts by hand for the license page of the `.app` and the
    /// `.deb`.
    #[test]
    fn the_license_page_lists_every_font_of_the_app() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let script = fs::read_to_string(root.join("../../scripts/notices.sh")).unwrap();
        let listed: BTreeSet<&str> = script
            .split("<<'FONTS'\n")
            .nth(1)
            .and_then(|rest| rest.split("\nFONTS\n").next())
            .expect("the list of fonts")
            .lines()
            .map(|line| line.split('|').next().unwrap())
            .collect();
        let carried: BTreeSet<String> = fs::read_dir(root.join("assets/fonts"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir())
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .filter(|dir| dir != "pt-mono")
            .collect();
        assert_eq!(listed, carried.iter().map(String::as_str).collect());
    }
}
