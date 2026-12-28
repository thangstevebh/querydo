//! querydo, the desktop app: a thin shell over `qd-engine` and `qd-store`.

pub mod about;
pub mod bridge;
pub mod bulk_dialog;
pub mod catalogs;
pub mod check;
pub mod collection_filter;
pub mod collection_tab;
pub mod connect;
pub mod connection_dialog;
pub mod copy_run;
pub mod copy_tables;
pub mod date_text;
pub mod dialog;
pub mod document_filter;
pub mod document_filter_box;
pub mod document_tree;
pub mod documents_tab;
pub mod drop_collection_dialog;
pub mod drop_index_dialog;
pub mod edit;
pub mod environments;
pub mod export;
pub mod export_file;
mod export_form;
pub mod export_tables;
pub mod file_panel;
pub mod filter;
pub mod filter_box;
pub mod filter_field;
pub mod find;
pub mod find_bar;
pub mod folders;
pub mod fonts;
pub mod frames;
pub mod free;
pub mod grid;
pub mod highlight;
pub mod history;
pub mod history_dialog;
pub mod host_key;
pub mod import_dialog;
pub mod index_dialog;
pub mod json_layout;
pub mod json_suggest;
pub mod key_links;
pub mod link_dialog;
pub mod logging;
pub mod menu_bar;
pub mod menu_row;
pub mod move_dialog;
pub mod new_collection_dialog;
pub mod order;
pub mod picked;
pub mod pins;
pub mod point_filter;
pub mod point_filter_box;
pub mod point_map;
pub mod point_view;
pub mod properties;
pub mod queries;
pub(crate) mod reader_export;
pub(crate) mod reader_parts;
pub(crate) mod reading;
pub mod result;
pub mod result_find;
pub mod result_view;
pub mod safety;
pub mod settings;
pub mod settings_dialog;
pub mod shortcuts;
pub mod sidebar;
pub mod sql_file;
pub mod suggest;
pub mod suggest_log;
pub mod summary;
pub mod system;
pub mod tab;
pub mod tab_groups;
pub mod table_data;
pub mod table_parts;
pub mod table_tab;
pub mod tables_run;
pub mod theme;
pub mod transaction;
pub mod tree;
pub mod tree_drag;
pub mod ui;
pub mod value_format;
pub mod value_panel;
pub mod visual;
pub mod visualize;
pub mod watchdog;
pub mod window;
pub mod workspace;

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui_kit::assets::{Assets, icon_assets};
use gpui_kit::*;

use qd_store::{ConnectionStore, Folder, OldFolder};

use crate::bridge::EngineBridge;
use crate::sidebar::Connections;

rust_i18n::i18n!("locales", fallback = "en");

/// How long quitting waits for the engine's tasks ("Thoát app").
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(2);

actions!(
    querydo,
    [
        Quit,
        NewConnection,
        RunStatement,
        RunScript,
        CancelRun,
        CopyCells,
        EditCell,
        SetNull,
        UndoEdit,
        AddRow,
        DuplicateRow,
        DeleteRow,
        UpdateAll,
        DeleteAll,
        NewTab,
        CloseTab,
        NextTab,
        PreviousTab,
        Tab1,
        Tab2,
        Tab3,
        Tab4,
        Tab5,
        Tab6,
        Tab7,
        Tab8,
        LastTab,
        OpenFile,
        SaveFile,
        SaveFileAs,
        ShowSuggestions,
        FormatSql,
        Find,
        FindNext,
        FindPrevious,
        ShowReplace,
        ReplaceAll,
        ShowHistory,
        ShowSettings,
        ShowAbout,
        ExportResult,
        ExportTables,
        CopyTables,
        HideResults,
        MaximizeResults,
        FollowForeignKey,
        GoBack,
        ExpandField,
        ChooseKind,
        SelectAllRows,
        ClearSelection,
        ExtendUp,
        ExtendDown,
        ExtendLeft,
        ExtendRight,
        ToggleSidebar,
        ToggleValuePanel,
        ShowShortcuts,
        HideApp,
        HideOthers,
        ShowAll,
        Minimize,
        Zoom,
        AutoCommit,
        ManualCommit,
        Commit,
        Rollback,
        TestConnection,
        RefreshConnection,
        DisconnectConnection,
        EditConnection,
        DeleteConnection,
        ConnectionName,
        NewFolder,
        DuplicateConnection,
        MoveToFolder,
    ]
);

icon_assets!(
    AppIcons,
    [
        ArrowDownAZ,
        ArrowDownWideNarrow,
        ArrowRightToLine,
        Binary,
        Braces,
        Calendar,
        CaseSensitive,
        Check,
        ChevronsDownUp,
        ChevronsUpDown,
        Clock,
        Code,
        Columns3,
        CopyPlus,
        CornerDownRight,
        Database,
        Download,
        FileCode,
        FileUp,
        FolderInput,
        FolderPlus,
        Funnel,
        FunnelX,
        GitCommitHorizontal,
        GripVertical,
        Info,
        KeyRound,
        Layers,
        Link,
        ListOrdered,
        ListPlus,
        Lock,
        Maximize2,
        Minimize2,
        PanelBottomClose,
        PanelBottomOpen,
        PanelRight,
        Pencil,
        Pin,
        PinOff,
        Plug,
        PlugZap,
        Regex,
        Replace,
        RotateCcwClock,
        Save,
        Server,
        ShieldAlert,
        SquareCode,
        SquareDashedText,
        SquareFunction,
        SquarePen,
        StepForward,
        Table2,
        Tag,
        TextAlignStart,
        Trash,
        TriangleAlert,
        Unplug,
        WholeWord,
        X,
        Zap,
    ]
);

/// The app's keys, from the table that the Keyboard Shortcuts page of Settings shows, after the
/// keys the menu bar shows.
pub fn bind_keys(cx: &mut App) {
    // Debug builds of the components bind ⌥⌘I to their inspector in every context, which
    // outranks Add Row in the grid.
    cx.bind_keys([KeyBinding::new(
        "alt-cmd-i",
        Unbind("inspector::ToggleInspector".into()),
        None,
    )]);
    cx.bind_keys(menu_bar::key_labels());
    cx.bind_keys(shortcuts::bindings());
    if cfg!(target_os = "linux") {
        cx.bind_keys(linux_keys());
    }
}

/// The menu row's keys, and Redo as the Edit menu writes it. The text fields of the components redo
/// with Ctrl+Y on Linux, which the app's History outranks: Redo had no key there.
pub fn linux_keys() -> Vec<KeyBinding> {
    let mut keys = menu_row::bindings();
    keys.push(KeyBinding::new(
        "ctrl-shift-z",
        gpui_kit::component::input::Redo,
        Some("Input"),
    ));
    keys
}

/// The component icons, and the few more the app draws.
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match AppIcons.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(AppIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

pub fn run() {
    let started = Instant::now();
    // Before the log, the settings and the stores read any path: they then find the moved folder.
    let moved = qd_store::move_old_folders(&[Folder::Config, Folder::Data]);
    let log_dir = logging::init();
    watchdog::start();
    tracing::info!(version = env!("CARGO_PKG_VERSION"), log_dir = ?log_dir, "starting");
    match moved {
        Ok(outcomes) => {
            for outcome in outcomes {
                match outcome {
                    OldFolder::Moved(to) => {
                        tracing::info!(to = ?to, "moved the folder of querydesk")
                    }
                    OldFolder::InUse(old) => {
                        workspace::OLD_APP_OPEN.store(true, Ordering::Relaxed);
                        tracing::warn!(old = ?old, "querydesk holds its folder: not moved");
                    }
                    OldFolder::Nothing => {}
                }
            }
        }
        Err(error) => tracing::error!("cannot move the folder of querydesk: {error}"),
    }
    let bridge = match EngineBridge::new() {
        Ok(bridge) => bridge,
        Err(error) => {
            tracing::error!("cannot start the engine runtime: {error}");
            eprintln!("querydo: cannot start the engine runtime: {error}");
            std::process::exit(1);
        }
    };

    gpui_kit::application()
        .with_assets(AppAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::component::set_locale("en");
            match ConnectionStore::default_dir() {
                Ok(dir) => cx.set_global(settings::AppSettings::open(&dir)),
                Err(error) => tracing::error!("no settings file: {error}"),
            }
            fonts::load(cx);
            theme::init(cx);
            cx.set_global(bridge);
            cx.set_global(file_panel::NativePanel);
            match ConnectionStore::open_default() {
                Ok(store) => cx.set_global(Connections(Arc::new(store))),
                Err(error) => tracing::error!("no saved connections: {error}"),
            }
            watchdog::beat(cx);
            frames::start(cx);

            cx.on_action(|_: &Quit, cx| cx.quit());
            bind_keys(cx);
            menu_bar::init(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.set_global(workspace::Workspaces::open(None));
            cx.set_global(history::History::open(None));

            window::open(started, cx);
            // After the window's own handler, which closes the sessions on this runtime.
            cx.on_app_quit(|cx| {
                cx.global_mut::<EngineBridge>().shutdown(SHUTDOWN_LIMIT);
                async {}
            })
            .detach();
            cx.activate(true);
        });
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    /// `rust-i18n` hands back the key itself when it is missing, so a typo would show on screen.
    #[test]
    fn every_key_in_the_code_is_in_the_string_table() {
        let mut keys = Vec::new();
        collect_keys(
            Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src")),
            &mut keys,
        );
        assert!(keys.len() > 10, "{keys:?}");
        let missing: Vec<_> = keys
            .iter()
            .filter(|key| rust_i18n::t!(key.as_str(), locale = "en") == key.as_str())
            .collect();
        assert!(missing.is_empty(), "not in locales/en.yml: {missing:?}");
    }

    /// Only the component icons and `AppIcons` are embedded; any other draws nothing, and the
    /// element is still there for the tests that find it by id.
    #[test]
    fn every_icon_in_the_code_is_embedded() {
        use gpui_kit::AssetSource as _;
        use gpui_kit::assets::IconName;

        let mut names = Vec::new();
        collect_icons(
            Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src")),
            &mut names,
        );
        names.sort();
        names.dedup();
        assert!(names.len() > 10, "{names:?}");
        let missing: Vec<_> = names
            .iter()
            .filter(|name| {
                let icon = IconName::ALL
                    .iter()
                    .find(|icon| format!("{icon:?}") == **name)
                    .unwrap_or_else(|| panic!("no icon {name}"));
                !matches!(super::AppAssets.load(&icon.path()), Ok(Some(_)))
            })
            .collect();
        assert!(missing.is_empty(), "add to `AppIcons`: {missing:?}");
    }

    fn collect_icons(dir: &Path, names: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect_icons(&path, names);
                continue;
            }
            let text = fs::read_to_string(&path).unwrap();
            for (at, found) in text.match_indices("IconName::") {
                let rest = &text[at + found.len()..];
                let name: String = rest
                    .chars()
                    .take_while(char::is_ascii_alphanumeric)
                    .collect();
                if name.starts_with(|c: char| c.is_ascii_uppercase()) && name != "ALL" {
                    names.push(name);
                }
            }
        }
    }

    fn collect_keys(dir: &Path, keys: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect_keys(&path, keys);
                continue;
            }
            let text = fs::read_to_string(&path).unwrap();
            for (at, _) in text.match_indices("t!(") {
                let before = text[..at].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '"') {
                    continue;
                }
                let rest = text[at + 3..].trim_start();
                if let Some(rest) = rest.strip_prefix('"') {
                    keys.push(rest[..rest.find('"').unwrap()].to_owned());
                }
            }
        }
    }
}
