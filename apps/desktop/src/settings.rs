//! What the Settings dialog changes: the theme and the font of the interface, and the font and size
//! of code text; and how the tree orders tables, which its menu changes. Kept in `settings.toml`
//! beside `connections.toml`; the CLI does not read it.

use std::fs;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::{App, Global};
use toml_edit::{DocumentMut, Item, Table, value};

use crate::tree::TableOrder;

pub const FILE_NAME: &str = "settings.toml";

/// The sizes of the Size list.
pub const SIZES: RangeInclusive<u8> = 11..=18;
pub const DEFAULT_SIZE: u8 = 13;
pub const DEFAULT_FONT: &str = crate::fonts::DEFAULT;
pub const DEFAULT_UI_FONT: &str = crate::fonts::UI_DEFAULT;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::System, Theme::Light, Theme::Dark];

    fn key(self) -> &'static str {
        match self {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|theme| theme.key() == text)
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Settings {
    pub theme: Theme,
    /// Of the interface; `font` is of code.
    pub ui_font: String,
    pub font: String,
    pub size: u8,
    /// The server checks the statement at the cursor without running it.
    pub check_statements: bool,
    /// Sort by Name or Sort by Size of the tree's Tables branch.
    pub table_order: TableOrder,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            ui_font: DEFAULT_UI_FONT.to_owned(),
            font: DEFAULT_FONT.to_owned(),
            size: DEFAULT_SIZE,
            check_statements: true,
            table_order: TableOrder::Name,
        }
    }
}

impl Settings {
    /// A value querydo can't use is its default, so a broken line never keeps the app from opening;
    /// the reasons come back for the log.
    pub fn parse(text: &str) -> (Self, Vec<String>) {
        let mut settings = Settings::default();
        let mut problems = Vec::new();
        let doc = match text.parse::<DocumentMut>() {
            Ok(doc) => doc,
            Err(error) => {
                problems.push(format!("not TOML: {error}"));
                return (settings, problems);
            }
        };
        let item = |table: &str, key: &str| doc.get(table).and_then(|table| table.get(key));
        if let Some(item) = item("appearance", "theme") {
            match item.as_str().and_then(Theme::parse) {
                Some(theme) => settings.theme = theme,
                None => problems.push(format!("appearance.theme: {} is not a theme", shown(item))),
            }
        }
        if let Some(item) = item("appearance", "font") {
            match item.as_str().and_then(crate::fonts::ui_choice) {
                Some(choice) => settings.ui_font = choice.name.to_owned(),
                None => problems.push(format!(
                    "appearance.font: {} is not a font of the Font list",
                    shown(item)
                )),
            }
        }
        if let Some(item) = item("editor", "font") {
            match item.as_str().and_then(crate::fonts::choice) {
                Some(choice) => settings.font = choice.name.to_owned(),
                None => problems.push(format!(
                    "editor.font: {} is not a font of the Font list",
                    shown(item)
                )),
            }
        }
        if let Some(item) = item("editor", "size") {
            match item
                .as_integer()
                .and_then(|size| u8::try_from(size).ok())
                .filter(|size| SIZES.contains(size))
            {
                Some(size) => settings.size = size,
                None => problems.push(format!(
                    "editor.size: {} is not a size from {} to {}",
                    shown(item),
                    SIZES.start(),
                    SIZES.end()
                )),
            }
        }
        if let Some(item) = item("editor", "check_statements") {
            match item.as_bool() {
                Some(on) => settings.check_statements = on,
                None => problems.push(format!(
                    "editor.check_statements: {} is not true or false",
                    shown(item)
                )),
            }
        }
        if let Some(item) = item("tree", "sort_tables") {
            match item.as_str() {
                Some("name") => settings.table_order = TableOrder::Name,
                Some("size") => settings.table_order = TableOrder::Size,
                _ => problems.push(format!(
                    "tree.sort_tables: {} is not \"name\" or \"size\"",
                    shown(item)
                )),
            }
        }
        (settings, problems)
    }

    /// The file with these values, keeping the rest of `old`: comments, and keys a later
    /// version may add.
    pub fn write_over(&self, old: &str) -> String {
        let mut doc = old.parse::<DocumentMut>().unwrap_or_default();
        let mut set = |table: &str, key: &str, item: Item| {
            if !doc.get(table).is_some_and(Item::is_table) {
                doc.insert(table, Item::Table(Table::new()));
            }
            doc[table][key] = item;
        };
        set("appearance", "theme", value(self.theme.key()));
        set("appearance", "font", value(self.ui_font.as_str()));
        set("editor", "font", value(self.font.as_str()));
        set("editor", "size", value(i64::from(self.size)));
        // Written only when off, the one value that is not the default.
        if self.check_statements {
            if let Some(editor) = doc.get_mut("editor").and_then(Item::as_table_mut) {
                editor.remove("check_statements");
            }
        } else {
            set("editor", "check_statements", value(false));
        }
        // Like `check_statements`, only Sort by Size, which is not the default, is written.
        match self.table_order {
            TableOrder::Name => {
                if let Some(tree) = doc.get_mut("tree").and_then(Item::as_table_mut) {
                    tree.remove("sort_tables");
                    if tree.is_empty() {
                        doc.remove("tree");
                    }
                }
            }
            TableOrder::Size => {
                if !doc.get("tree").is_some_and(Item::is_table) {
                    doc.insert("tree", Item::Table(Table::new()));
                }
                doc["tree"]["sort_tables"] = value("size");
            }
        }
        doc.to_string()
    }
}

/// A value as the file writes it, without the spaces around it.
fn shown(item: &Item) -> String {
    item.to_string().trim().to_owned()
}

/// The settings in use, and the file they are written to; none in tests that do not set one.
pub struct AppSettings {
    pub settings: Settings,
    path: Option<PathBuf>,
}

impl Global for AppSettings {}

impl AppSettings {
    /// Reads `settings.toml` in `dir`; no file is the defaults.
    pub fn open(dir: &Path) -> Self {
        let path = dir.join(FILE_NAME);
        let settings = match fs::read_to_string(&path) {
            Ok(text) => {
                let (settings, problems) = Settings::parse(&text);
                for problem in problems {
                    tracing::warn!(path = %path.display(), "settings: {problem}; using the default");
                }
                settings
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(error) => {
                tracing::warn!(path = %path.display(), "cannot read the settings: {error}");
                Settings::default()
            }
        };
        Self {
            settings,
            path: Some(path),
        }
    }

    /// Settings that are never written.
    pub fn in_memory(settings: Settings) -> Self {
        Self {
            settings,
            path: None,
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let old = fs::read_to_string(path).unwrap_or_default();
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        write_file(path, &self.settings.write_over(&old))
    }
}

pub fn get(cx: &App) -> Settings {
    cx.try_global::<AppSettings>()
        .map(|app| app.settings.clone())
        .unwrap_or_default()
}

/// Changes the settings and writes the file; the change holds for this run even when the write
/// fails, and the error says why.
pub fn change(cx: &mut App, edit: impl FnOnce(&mut Settings)) -> std::io::Result<()> {
    if !cx.has_global::<AppSettings>() {
        cx.set_global(AppSettings::in_memory(Settings::default()));
    }
    let app = cx.global_mut::<AppSettings>();
    let before = app.settings.clone();
    edit(&mut app.settings);
    if app.settings == before {
        return Ok(());
    }
    app.save()
}

/// Through a temporary file and a rename, so a crash midway leaves the old file.
fn write_file(path: &Path, text: &str) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let written = fs::write(&temp, text).and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_FONT, DEFAULT_SIZE, DEFAULT_UI_FONT, Settings, TableOrder, Theme};

    #[test]
    fn no_file_and_an_empty_file_are_the_defaults() {
        let (settings, problems) = Settings::parse("");
        assert_eq!(settings, Settings::default());
        assert!(problems.is_empty());
        assert_eq!(
            Settings::default(),
            Settings {
                theme: Theme::System,
                ui_font: DEFAULT_UI_FONT.into(),
                font: DEFAULT_FONT.into(),
                size: DEFAULT_SIZE,
                check_statements: true,
                table_order: TableOrder::Name,
            }
        );
    }

    #[test]
    fn the_file_reads_back_what_was_written() {
        let settings = Settings {
            theme: Theme::Dark,
            ui_font: "Inter".into(),
            font: "IBM Plex Mono".into(),
            size: 15,
            check_statements: true,
            table_order: TableOrder::Name,
        };
        let text = settings.write_over("");
        assert_eq!(
            text,
            "[appearance]\ntheme = \"dark\"\nfont = \"Inter\"\n\n[editor]\nfont = \"IBM Plex Mono\"\nsize = 15\n"
        );
        assert_eq!(Settings::parse(&text), (settings, Vec::new()));
    }

    #[test]
    fn check_statements_is_written_only_when_off() {
        let off = Settings {
            check_statements: false,
            ..Settings::default()
        };
        let text = off.write_over("# mine\n[editor]\nsize = 14\n");
        assert!(text.contains("check_statements = false"), "{text}");
        assert!(text.starts_with("# mine\n"), "{text}");
        assert_eq!(Settings::parse(&text).0, off);
        let on = Settings::default().write_over(&text);
        assert!(!on.contains("check_statements"), "{on}");
        assert!(Settings::parse(&on).0.check_statements);

        let (settings, problems) = Settings::parse("[editor]\ncheck_statements = \"no\"\n");
        assert!(settings.check_statements);
        assert_eq!(
            problems,
            ["editor.check_statements: \"no\" is not true or false"]
        );
    }

    /// Sort by Size is written under `[tree]`; Sort by Name, the default, takes the key away, and
    /// the table with it when nothing else is in it.
    #[test]
    fn sort_tables_is_written_only_for_size() {
        let by_size = Settings {
            table_order: TableOrder::Size,
            ..Settings::default()
        };
        let text = by_size.write_over("# mine\n[editor]\nsize = 14\n");
        assert!(text.starts_with("# mine\n"), "{text}");
        assert!(
            text.ends_with("\n[tree]\nsort_tables = \"size\"\n"),
            "{text}"
        );
        assert_eq!(Settings::parse(&text), (by_size, Vec::new()));

        let by_name = Settings::default().write_over(&text);
        assert!(!by_name.contains("tree"), "{by_name}");
        assert_eq!(Settings::parse(&by_name).0.table_order, TableOrder::Name);
        let kept = Settings::default().write_over("[tree]\nsort_tables = \"size\"\nlater = 1\n");
        assert!(kept.contains("[tree]\nlater = 1\n"), "{kept}");
        assert_eq!(
            Settings::parse("[tree]\nsort_tables = \"name\"\n"),
            (Settings::default(), Vec::new())
        );

        for bad in ["\"Size\"", "\"rows\"", "true"] {
            let (settings, problems) = Settings::parse(&format!("[tree]\nsort_tables = {bad}\n"));
            assert_eq!(settings.table_order, TableOrder::Name, "{bad}");
            assert_eq!(
                problems,
                [format!(
                    "tree.sort_tables: {bad} is not \"name\" or \"size\""
                )]
            );
        }
    }

    #[test]
    fn a_bad_value_falls_back_alone_and_says_why() {
        let text =
            "[appearance]\ntheme = \"sepia\"\n\n[editor]\nfont = \"Source Code Pro\"\nsize = 40\n";
        let (settings, problems) = Settings::parse(text);
        assert_eq!(
            settings,
            Settings {
                theme: Theme::System,
                ui_font: DEFAULT_UI_FONT.into(),
                font: "Source Code Pro".into(),
                size: DEFAULT_SIZE,
                check_statements: true,
                table_order: TableOrder::Name,
            }
        );
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert_eq!(
            problems[0], "appearance.theme: \"sepia\" is not a theme",
            "{problems:?}"
        );
        assert!(problems[1].contains("from 11 to 18"), "{problems:?}");

        for size in ["10", "19", "-3", "\"13\"", "13.5"] {
            let (settings, problems) = Settings::parse(&format!("[editor]\nsize = {size}\n"));
            assert_eq!(settings.size, DEFAULT_SIZE, "{size}");
            assert_eq!(problems.len(), 1, "{size}");
        }
        for size in [11, 18] {
            let (settings, problems) = Settings::parse(&format!("[editor]\nsize = {size}\n"));
            assert_eq!((settings.size, problems.len()), (size, 0));
        }
        let (settings, problems) = Settings::parse("[editor]\nfont = \"  \"\n");
        assert_eq!((settings.font.as_str(), problems.len()), (DEFAULT_FONT, 1));
    }

    #[test]
    fn only_a_font_of_the_list_is_kept() {
        for font in [
            "Fira Code",
            "JetBrains Mono NL",
            "jetbrains mono",
            "Helvetica",
            "1",
        ] {
            let (settings, problems) = Settings::parse(&format!("[editor]\nfont = \"{font}\"\n"));
            assert_eq!(settings.font, DEFAULT_FONT, "{font}");
            assert_eq!(
                problems,
                [format!(
                    "editor.font: \"{font}\" is not a font of the Font list"
                )]
            );
        }
        let (settings, problems) = Settings::parse("[editor]\nfont = 13\n");
        assert_eq!((settings.font.as_str(), problems.len()), (DEFAULT_FONT, 1));
        for choice in crate::fonts::CHOICES {
            let text = format!("[editor]\nfont = \"{}\"\n", choice.name);
            assert_eq!(Settings::parse(&text).0.font, choice.name);
        }
        let (settings, problems) = Settings::parse("[editor]\nfont = \"Menlo\"\n");
        if cfg!(target_os = "macos") {
            assert_eq!((settings.font.as_str(), problems.len()), ("Menlo", 0));
        } else {
            assert_eq!((settings.font.as_str(), problems.len()), (DEFAULT_FONT, 1));
        }
    }

    #[test]
    fn only_an_interface_font_of_the_list_is_kept() {
        for font in [
            "SF Pro",
            ".SystemUIFont",
            "system",
            "inter",
            "JetBrains Mono",
            "Mona Sans Mono",
            "",
        ] {
            let (settings, problems) =
                Settings::parse(&format!("[appearance]\nfont = \"{font}\"\n"));
            assert_eq!(settings.ui_font, DEFAULT_UI_FONT, "{font}");
            assert_eq!(
                problems,
                [format!(
                    "appearance.font: \"{font}\" is not a font of the Font list"
                )]
            );
        }
        let (settings, problems) = Settings::parse("[appearance]\nfont = true\n");
        assert_eq!(
            (settings.ui_font.as_str(), problems.len()),
            (DEFAULT_UI_FONT, 1)
        );
        for choice in crate::fonts::UI_CHOICES {
            let text = format!("[appearance]\nfont = \"{}\"\n", choice.name);
            let settings = Settings {
                ui_font: choice.name.into(),
                ..Settings::default()
            };
            assert_eq!(Settings::parse(&text), (settings, Vec::new()));
        }
        let (settings, _) =
            Settings::parse("[appearance]\nfont = \"Inter\"\n[editor]\nfont = \"Inter\"\n");
        assert_eq!(
            (settings.ui_font.as_str(), settings.font.as_str()),
            ("Inter", DEFAULT_FONT),
            "each list keeps its own fonts"
        );
    }

    #[test]
    fn a_file_that_is_not_toml_is_the_defaults() {
        let (settings, problems) = Settings::parse("[editor\nsize = 15");
        assert_eq!(settings, Settings::default());
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("not TOML"), "{problems:?}");
    }

    #[test]
    fn a_write_keeps_comments_and_keys_it_does_not_know() {
        let old = "# my settings\n[editor]\n# bigger on the monitor\nsize = 14\nligatures = true\n\n[later]\nkey = 1\n";
        let settings = Settings {
            size: 16,
            ..Settings::default()
        };
        let text = settings.write_over(old);
        assert!(text.starts_with("# my settings\n"), "{text}");
        assert!(
            text.contains("# bigger on the monitor\nsize = 16\n"),
            "{text}"
        );
        assert!(text.contains("ligatures = true"), "{text}");
        assert!(text.contains("[later]\nkey = 1"), "{text}");
        assert!(text.contains("theme = \"system\""), "{text}");
        assert_eq!(Settings::parse(&text).0, settings);
    }

    #[test]
    fn a_broken_file_is_written_over() {
        let text = Settings::default().write_over("[editor\nsize =");
        assert_eq!(Settings::parse(&text), (Settings::default(), Vec::new()));
    }
}
