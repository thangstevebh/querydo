//! The app's keys: one table, which `bind_keys` binds and the Keyboard Shortcuts page of Settings
//! shows.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;

use gpui_kit::component::input;
use gpui_kit::{Action, KeyBinding, SharedString};
use rust_i18n::t;

use crate::grid::documents;
use crate::{
    AddRow, CancelRun, ChooseKind, ClearSelection, CloseTab, CopyCells, DeleteRow, DuplicateRow,
    EditCell, ExpandField, ExportResult, ExtendDown, ExtendLeft, ExtendRight, ExtendUp, Find,
    FindNext, FindPrevious, FollowForeignKey, FormatSql, GoBack, HideResults, LastTab,
    MaximizeResults, Minimize, NewConnection, NewTab, NextTab, OpenFile, PreviousTab, Quit,
    RefreshConnection, ReplaceAll, RunScript, RunStatement, SaveFile, SaveFileAs, SelectAllRows,
    SetNull, ShowHistory, ShowReplace, ShowSettings, ShowSuggestions, Tab1, Tab2, Tab3, Tab4, Tab5,
    Tab6, Tab7, Tab8, ToggleSidebar, UndoEdit, dialog, history_dialog, result_view, sidebar,
    table_tab, ui, visual,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    General,
    Tabs,
    Editor,
    Results,
    Visual,
    SchemaTree,
    History,
    Dialogs,
    Lists,
}

impl Group {
    pub const ALL: [Group; 9] = [
        Group::General,
        Group::Tabs,
        Group::Editor,
        Group::Results,
        Group::Visual,
        Group::SchemaTree,
        Group::History,
        Group::Dialogs,
        Group::Lists,
    ];

    pub fn name(self) -> SharedString {
        match self {
            Group::General => t!("shortcuts.group.general"),
            Group::Tabs => t!("shortcuts.group.tabs"),
            Group::Editor => t!("shortcuts.group.editor"),
            Group::Results => t!("shortcuts.group.results"),
            Group::Visual => t!("shortcuts.group.visual"),
            Group::SchemaTree => t!("shortcuts.group.schema_tree"),
            Group::History => t!("shortcuts.group.history"),
            Group::Dialogs => t!("shortcuts.group.dialogs"),
            Group::Lists => t!("shortcuts.group.lists"),
        }
        .into()
    }
}

/// How the page writes a command with more than one key: `⌃⇥ or ⇧⌘]`, `⌘1 to ⌘8`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Join {
    Or,
    To,
}

type Bind = fn(&'static str) -> KeyBinding;

pub struct Shortcut {
    pub group: Group,
    name: fn() -> SharedString,
    /// The keys in GPUI's notation, each with its binding; `None` for a key bound under another
    /// row, shown here too because the place gives it another meaning, or one the place takes
    /// itself.
    keys: &'static [(&'static str, Option<Bind>)],
    pub join: Join,
}

impl Shortcut {
    pub fn name(&self) -> SharedString {
        (self.name)()
    }

    pub fn keys(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.keys.iter().map(|(key, _)| *key)
    }

    /// What the page writes: every key of `Or`, the first and the last of `To`.
    pub fn shown_keys(&self) -> Vec<&'static str> {
        match (self.join, self.keys) {
            (Join::To, [first, .., last]) => vec![first.0, last.0],
            _ => self.keys().collect(),
        }
    }
}

macro_rules! bind {
    ($action:expr) => {
        Some(|key: &'static str| KeyBinding::new(key, $action, None))
    };
    ($action:expr, $context:expr) => {
        Some(|key: &'static str| KeyBinding::new(key, $action, Some($context)))
    };
}

macro_rules! row {
    ($group:ident, $name:literal, [$(($key:literal, $bind:expr)),+ $(,)?]) => {
        row!($group, $name, [$(($key, $bind)),+], Join::Or)
    };
    ($group:ident, $name:literal, [$(($key:literal, $bind:expr)),+ $(,)?], $join:expr) => {
        Shortcut {
            group: Group::$group,
            name: || t!($name).into(),
            keys: &[$(($key, $bind)),+],
            join: $join,
        }
    };
}

const GRID: &str = result_view::GRID_CONTEXT;
const CANVAS: &str = visual::CONTEXT;
const ZOOMABLE: &str = visual::ZOOM_CONTEXT;
const TREE: &str = sidebar::TREE_CONTEXT;
const HISTORY: &str = history_dialog::CONTEXT;
const DIALOG: &str = dialog::CONTEXT;
const LIST: &str = ui::LIST;
const MENU: &str = ui::MENU;
const PICKER: &str = ui::PICKER;
const SEGMENTS: &str = ui::SEGMENTS;
const CALENDAR: &str = ui::CALENDAR;

pub static SHORTCUTS: &[Shortcut] = &[
    row!(
        General,
        "shortcuts.new_connection",
        [("cmd-n", bind!(NewConnection))]
    ),
    row!(General, "shortcuts.open_file", [("cmd-o", bind!(OpenFile))]),
    row!(General, "shortcuts.save", [("cmd-s", bind!(SaveFile))]),
    row!(
        General,
        "shortcuts.save_as",
        [("cmd-shift-s", bind!(SaveFileAs))]
    ),
    row!(
        General,
        "shortcuts.history",
        [("cmd-y", bind!(ShowHistory))]
    ),
    row!(
        General,
        "shortcuts.hide_sidebar",
        [("ctrl-cmd-s", bind!(ToggleSidebar))]
    ),
    // The connection of the menu bar's Connection menu; in the tree, the branch picked.
    row!(
        General,
        "shortcuts.refresh",
        [("cmd-r", bind!(RefreshConnection))]
    ),
    row!(
        General,
        "shortcuts.settings",
        [("cmd-,", bind!(ShowSettings))]
    ),
    row!(General, "shortcuts.quit", [("cmd-q", bind!(Quit))]),
    // Hiding an app is macOS's own: a Linux desktop has no Hide.
    #[cfg(not(target_os = "linux"))]
    row!(
        General,
        "shortcuts.hide_app",
        [("cmd-h", bind!(crate::HideApp))]
    ),
    #[cfg(not(target_os = "linux"))]
    row!(
        General,
        "shortcuts.hide_others",
        [("alt-cmd-h", bind!(crate::HideOthers))]
    ),
    row!(General, "shortcuts.minimize", [("cmd-m", bind!(Minimize))]),
    row!(Tabs, "shortcuts.new_tab", [("cmd-t", bind!(NewTab))]),
    row!(Tabs, "shortcuts.close_tab", [("cmd-w", bind!(CloseTab))]),
    row!(
        Tabs,
        "shortcuts.next_tab",
        [
            ("ctrl-tab", bind!(NextTab)),
            ("cmd-shift-]", bind!(NextTab))
        ]
    ),
    row!(
        Tabs,
        "shortcuts.previous_tab",
        [
            ("ctrl-shift-tab", bind!(PreviousTab)),
            ("cmd-shift-[", bind!(PreviousTab)),
        ]
    ),
    row!(
        Tabs,
        "shortcuts.go_to_tab",
        [
            ("cmd-1", bind!(Tab1)),
            ("cmd-2", bind!(Tab2)),
            ("cmd-3", bind!(Tab3)),
            ("cmd-4", bind!(Tab4)),
            ("cmd-5", bind!(Tab5)),
            ("cmd-6", bind!(Tab6)),
            ("cmd-7", bind!(Tab7)),
            ("cmd-8", bind!(Tab8)),
        ],
        Join::To
    ),
    row!(Tabs, "shortcuts.last_tab", [("cmd-9", bind!(LastTab))]),
    // The editor passes `Cmd+Enter` on.
    row!(
        Editor,
        "shortcuts.run",
        [("cmd-enter", bind!(RunStatement))]
    ),
    row!(
        Editor,
        "shortcuts.run_script",
        [("cmd-shift-enter", bind!(RunScript))]
    ),
    row!(Editor, "shortcuts.cancel", [("cmd-.", bind!(CancelRun))]),
    // Suggestions: Ctrl+Space also, where macOS does not keep it for input sources.
    row!(
        Editor,
        "shortcuts.show_suggestions",
        [
            ("cmd-i", bind!(ShowSuggestions)),
            ("ctrl-space", bind!(ShowSuggestions)),
        ]
    ),
    // The WHERE and ORDER BY fields of Data.
    row!(
        Editor,
        "shortcuts.expand_field",
        [("alt-enter", bind!(ExpandField, table_tab::FIELD_CONTEXT))]
    ),
    row!(
        Editor,
        "shortcuts.format_sql",
        [("shift-alt-f", bind!(FormatSql))]
    ),
    // The editors pass `Cmd+F` on: neither is `searchable`.
    row!(Editor, "shortcuts.find", [("cmd-f", bind!(Find))]),
    row!(Editor, "shortcuts.find_next", [("cmd-g", bind!(FindNext))]),
    row!(
        Editor,
        "shortcuts.find_previous",
        [("cmd-shift-g", bind!(FindPrevious))]
    ),
    row!(
        Editor,
        "shortcuts.replace",
        [("alt-cmd-f", bind!(ShowReplace))]
    ),
    row!(
        Editor,
        "shortcuts.replace_all",
        [("alt-cmd-enter", bind!(ReplaceAll))]
    ),
    row!(
        Results,
        "shortcuts.copy_cells",
        [("cmd-c", bind!(CopyCells, GRID))]
    ),
    row!(
        Results,
        "shortcuts.edit_cell",
        [("enter", bind!(EditCell, GRID))]
    ),
    row!(
        Results,
        "shortcuts.set_null",
        [("cmd-shift-n", bind!(SetNull, GRID))]
    ),
    row!(
        Results,
        "shortcuts.undo_edit",
        [("cmd-z", bind!(UndoEdit, GRID))]
    ),
    row!(
        Results,
        "shortcuts.choose_kind",
        [("alt-down", bind!(ChooseKind, documents::KIND_CONTEXT))]
    ),
    // `Cmd+I` is Show Suggestions.
    row!(
        Results,
        "shortcuts.add_row",
        [("alt-cmd-i", bind!(AddRow, GRID))]
    ),
    row!(
        Results,
        "shortcuts.duplicate_row",
        [("cmd-d", bind!(DuplicateRow, GRID))]
    ),
    row!(
        Results,
        "shortcuts.delete_row",
        [("cmd-backspace", bind!(DeleteRow, GRID))]
    ),
    row!(
        Results,
        "shortcuts.export",
        [("cmd-shift-e", bind!(ExportResult))]
    ),
    row!(
        Results,
        "shortcuts.hide_results",
        [("cmd-j", bind!(HideResults))]
    ),
    row!(
        Results,
        "shortcuts.maximize_results",
        [("cmd-shift-j", bind!(MaximizeResults))]
    ),
    // Bound under Editor: in the grid they find in its results.
    row!(Results, "shortcuts.find_in_results", [("cmd-f", None)]),
    row!(Results, "shortcuts.find_next", [("cmd-g", None)]),
    row!(Results, "shortcuts.find_previous", [("cmd-shift-g", None)]),
    // The grid takes Space itself, so a cell being edited still types it.
    row!(Results, "shortcuts.value_panel", [("space", None)]),
    // In Foreign Keys and References of Properties; in a grid whose rows come from a table.
    row!(
        Results,
        "shortcuts.follow_foreign_key",
        [("cmd-down", bind!(FollowForeignKey, GRID))]
    ),
    // To the tab a foreign key was followed from.
    row!(Results, "shortcuts.back", [("cmd-[", bind!(GoBack))]),
    // The rows shown, picked on their numbers.
    row!(
        Results,
        "shortcuts.select_all_rows",
        [("cmd-a", bind!(SelectAllRows, GRID))]
    ),
    // The grid's own selection goes first: a cell, or a row picked alone.
    row!(
        Results,
        "shortcuts.clear_selection",
        [("escape", bind!(ClearSelection, GRID))]
    ),
    // A block of cells from the cell selected.
    row!(
        Results,
        "shortcuts.extend_selection",
        [
            ("shift-up", bind!(ExtendUp, GRID)),
            ("shift-down", bind!(ExtendDown, GRID)),
            ("shift-left", bind!(ExtendLeft, GRID)),
            ("shift-right", bind!(ExtendRight, GRID))
        ]
    ),
    row!(
        Visual,
        "shortcuts.undo",
        [("cmd-z", bind!(input::Undo, CANVAS))]
    ),
    row!(
        Visual,
        "shortcuts.redo",
        [("cmd-shift-z", bind!(input::Redo, CANVAS))]
    ),
    row!(
        Visual,
        "shortcuts.zoom_in",
        [
            ("cmd-=", bind!(visual::ZoomCanvasIn, ZOOMABLE)),
            ("cmd-+", bind!(visual::ZoomCanvasIn, ZOOMABLE))
        ]
    ),
    row!(
        Visual,
        "shortcuts.zoom_out",
        [("cmd--", bind!(visual::ZoomCanvasOut, ZOOMABLE))]
    ),
    row!(
        Visual,
        "shortcuts.zoom_actual",
        [("cmd-0", bind!(visual::ZoomCanvasActual, ZOOMABLE))]
    ),
    row!(
        Visual,
        "shortcuts.edit_picked",
        [("enter", bind!(visual::EditPicked, CANVAS))]
    ),
    row!(
        Visual,
        "shortcuts.remove_picked",
        [
            ("backspace", bind!(visual::RemovePicked, CANVAS)),
            ("delete", bind!(visual::RemovePicked, CANVAS))
        ]
    ),
    row!(
        Visual,
        "shortcuts.leave_picked",
        [("escape", bind!(visual::LeavePicked, CANVAS))]
    ),
    row!(
        Visual,
        "shortcuts.next_cell",
        [("tab", bind!(visual::NextCell, CANVAS))]
    ),
    row!(
        Visual,
        "shortcuts.previous_cell",
        [("shift-tab", bind!(visual::PreviousCell, CANVAS))]
    ),
    row!(
        Visual,
        "shortcuts.outer_canvas",
        [("cmd-[", bind!(visual::OuterCanvas, CANVAS))]
    ),
    row!(
        SchemaTree,
        "shortcuts.move_up",
        [("up", bind!(sidebar::SelectPrevious, TREE))]
    ),
    row!(
        SchemaTree,
        "shortcuts.move_down",
        [("down", bind!(sidebar::SelectNext, TREE))]
    ),
    row!(
        SchemaTree,
        "shortcuts.expand",
        [("right", bind!(sidebar::OpenNode, TREE))]
    ),
    row!(
        SchemaTree,
        "shortcuts.collapse",
        [("left", bind!(sidebar::CloseNode, TREE))]
    ),
    row!(
        SchemaTree,
        "shortcuts.open",
        [("enter", bind!(sidebar::ActivateNode, TREE))]
    ),
    row!(
        SchemaTree,
        "shortcuts.copy_name",
        [("cmd-c", bind!(sidebar::CopyName, TREE))]
    ),
    row!(
        SchemaTree,
        "shortcuts.filter",
        [("cmd-f", bind!(sidebar::FilterTree, TREE))]
    ),
    row!(
        History,
        "shortcuts.delete",
        [("cmd-backspace", bind!(history_dialog::DeleteEntry, HISTORY))]
    ),
    // The dialog's default button, bound under Dialogs.
    row!(History, "shortcuts.open_in_new_tab", [("enter", None)]),
    row!(
        Dialogs,
        "shortcuts.default_button",
        [("enter", bind!(dialog::Confirm, DIALOG))]
    ),
    row!(
        Dialogs,
        "shortcuts.cancel",
        [("escape", bind!(dialog::Dismiss, DIALOG))]
    ),
    // The menus, pickers, lists and segmented controls.
    row!(
        Lists,
        "shortcuts.open_menu",
        [
            ("space", None),
            ("down", bind!(ui::OpenMenu, PICKER)),
            ("enter", bind!(ui::OpenMenu, PICKER))
        ]
    ),
    row!(Lists, "shortcuts.move_up", [("up", bind!(ui::Up, LIST))]),
    row!(
        Lists,
        "shortcuts.move_down",
        [("down", bind!(ui::Down, LIST))]
    ),
    row!(
        Lists,
        "shortcuts.first_item",
        [("home", bind!(ui::First, LIST))]
    ),
    row!(
        Lists,
        "shortcuts.last_item",
        [("end", bind!(ui::Last, LIST))]
    ),
    row!(
        Lists,
        "shortcuts.choose",
        [("enter", bind!(ui::Choose, MENU))]
    ),
    row!(
        Lists,
        "shortcuts.close_menu",
        [("escape", bind!(ui::Close, MENU))]
    ),
    // An item that opens a menu beside it.
    row!(
        Lists,
        "shortcuts.open_submenu",
        [("right", bind!(ui::OpenSub, MENU))]
    ),
    row!(
        Lists,
        "shortcuts.close_submenu",
        [("left", bind!(ui::CloseSub, MENU))]
    ),
    row!(
        Lists,
        "shortcuts.previous_choice",
        [("left", bind!(ui::PreviousChoice, SEGMENTS))]
    ),
    row!(
        Lists,
        "shortcuts.next_choice",
        [("right", bind!(ui::NextChoice, SEGMENTS))]
    ),
    // The field's ↓ is taken from the field itself, before its own.
    row!(Lists, "shortcuts.show_calendar", [("down", None)]),
    row!(
        Lists,
        "shortcuts.previous_day",
        [("left", bind!(ui::PreviousDay, CALENDAR))]
    ),
    row!(
        Lists,
        "shortcuts.next_day",
        [("right", bind!(ui::NextDay, CALENDAR))]
    ),
    row!(
        Lists,
        "shortcuts.previous_week",
        [("up", bind!(ui::PreviousWeek, CALENDAR))]
    ),
    row!(
        Lists,
        "shortcuts.next_week",
        [("down", bind!(ui::NextWeek, CALENDAR))]
    ),
];

pub fn bindings() -> Vec<KeyBinding> {
    SHORTCUTS
        .iter()
        .flat_map(|shortcut| shortcut.keys.iter())
        .filter_map(|(key, bind)| bind.map(|bind| bind(bound_static(key))))
        .collect()
}

/// The first key of the table that runs `action`, as the table writes it: the key a menu shows
/// beside the command.
pub fn key_of(action: &dyn Action) -> Option<&'static str> {
    static KEYS: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut keys = HashMap::new();
        for shortcut in SHORTCUTS {
            for (key, bind) in shortcut.keys {
                if let Some(bind) = bind {
                    keys.entry(bind(key).action().name()).or_insert(*key);
                }
            }
        }
        keys
    })
    .get(action.name())
    .copied()
}

/// `bound` of a key of the table, kept for the life of the app, as GPUI takes the keys.
fn bound_static(key: &'static str) -> &'static str {
    static LINUX: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    if SYSTEM == System::Mac {
        return key;
    }
    LINUX
        .get_or_init(|| {
            SHORTCUTS
                .iter()
                .flat_map(Shortcut::keys)
                .map(|key| {
                    let linux: &'static str = bound_in(key, System::Linux).leak();
                    (key, linux)
                })
                .collect()
        })
        .get(key)
        .copied()
        .unwrap_or(key)
}

/// Whose keys and labels: the table is written for macOS, and Linux reads it its own way.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum System {
    Mac,
    Linux,
}

pub const SYSTEM: System = if cfg!(target_os = "linux") {
    System::Linux
} else {
    System::Mac
};

/// A key of the table as this system binds it.
pub fn bound(key: &str) -> String {
    bound_in(key, SYSTEM)
}

/// On Linux `cmd` is Ctrl, as other Linux apps have it, and with Ctrl already there it is
/// Ctrl+Alt: `ctrl-cmd-s` is `ctrl-alt-s`.
pub fn bound_in(key: &str, system: System) -> String {
    if system == System::Mac {
        return key.to_owned();
    }
    let (modifiers, last) = split(key);
    let has = |modifier| modifiers.contains(&modifier);
    let cmd = has("cmd");
    let mut linux = String::new();
    for (on, modifier) in [
        (has("ctrl") || cmd, "ctrl"),
        (has("alt") || (cmd && has("ctrl")), "alt"),
        (has("shift"), "shift"),
    ] {
        if on {
            linux.push_str(modifier);
            linux.push('-');
        }
    }
    linux.push_str(last);
    linux
}

/// A key of the table in parts, as this system writes it: `cmd-shift-enter` is `⇧ ⌘ ↵` on
/// macOS, in the order of its menus, and `Ctrl Shift Enter` on Linux.
pub fn parts(key: &str) -> Vec<&'static str> {
    parts_in(key, SYSTEM)
}

pub fn parts_in(key: &str, system: System) -> Vec<&'static str> {
    let key = bound_in(key, system);
    let (modifiers, last) = split(&key);
    let order: &[&str] = match system {
        System::Mac => &["ctrl", "alt", "shift", "cmd"],
        System::Linux => &["ctrl", "alt", "shift"],
    };
    let mut parts: Vec<&'static str> = order
        .iter()
        .filter(|modifier| modifiers.contains(modifier))
        .filter_map(|modifier| modifier_part(modifier, system))
        .collect();
    parts.push(key_part(last, system));
    parts
}

/// What a tooltip or a menu writes: `⇧⌘S` on macOS, `Ctrl+Shift+S` on Linux.
pub fn label(key: &str) -> String {
    label_in(key, SYSTEM)
}

pub fn label_in(key: &str, system: System) -> String {
    let parts = parts_in(key, system);
    match system {
        System::Mac => parts.concat(),
        System::Linux => parts.join("+"),
    }
}

fn split(key: &str) -> (Vec<&str>, &str) {
    if let Some(modifiers) = key.strip_suffix("--") {
        return (modifiers.split('-').collect(), "-");
    }
    let mut parts: Vec<&str> = key.split('-').collect();
    let last = parts.pop().unwrap_or_default();
    (parts, last)
}

fn modifier_part(word: &str, system: System) -> Option<&'static str> {
    Some(match (word, system) {
        ("ctrl" | "control", System::Mac) => "⌃",
        ("alt" | "option" | "opt", System::Mac) => "⌥",
        ("shift", System::Mac) => "⇧",
        ("cmd" | "command", System::Mac) => "⌘",
        ("ctrl" | "control", System::Linux) => "Ctrl",
        ("alt" | "option" | "opt", System::Linux) => "Alt",
        ("shift", System::Linux) => "Shift",
        _ => return None,
    })
}

fn key_part(key: &str, system: System) -> &'static str {
    const PLAIN: &[&str] = &[
        "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R",
        "S", "T", "U", "V", "W", "X", "Y", "Z", "0", "1", "2", "3", "4", "5", "6", "7", "8", "9",
        ",", ".", "[", "]", "/", ";", "'", "`", "=", "-", "+",
    ];
    match (key, system) {
        ("enter", System::Mac) => "↵",
        ("tab", System::Mac) => "⇥",
        ("backspace", System::Mac) => "⌫",
        ("enter", System::Linux) => "Enter",
        ("tab", System::Linux) => "Tab",
        ("backspace", System::Linux) => "Backspace",
        ("delete", System::Mac) => "⌦",
        ("delete", System::Linux) => "Delete",
        ("escape", _) => "Esc",
        ("space", _) => "Space",
        ("home", _) => "Home",
        ("end", _) => "End",
        ("up", _) => "↑",
        ("down", _) => "↓",
        ("left", _) => "←",
        ("right", _) => "→",
        _ => PLAIN
            .iter()
            .find(|plain| plain.eq_ignore_ascii_case(key))
            .copied()
            .unwrap_or("?"),
    }
}

/// A word of a search, as a key: `shift`, `enter`, `⇧`, `n`.
fn key_words(query: &str, system: System) -> Option<Vec<&'static str>> {
    let mut wanted = Vec::new();
    for word in query.split(|c: char| c.is_whitespace() || c == '+') {
        if word.is_empty() {
            continue;
        }
        let lower = word.to_lowercase();
        let named = modifier_part(&lower, system).or(match lower.as_str() {
            "enter" | "return" => Some(key_part("enter", system)),
            "esc" | "escape" => Some(key_part("escape", system)),
            "delete" | "backspace" => Some(key_part("backspace", system)),
            "tab" | "space" | "home" | "end" | "up" | "down" | "left" | "right" => {
                Some(key_part(&lower, system))
            }
            _ => None,
        });
        if let Some(part) = named {
            wanted.push(part);
            continue;
        }
        let signs: &[&str] = match system {
            System::Mac => &["⌃", "⌥", "⇧", "⌘", "↵", "⇥", "⌫", "↑", "↓", "←", "→"],
            System::Linux => &["↑", "↓", "←", "→"],
        };
        let parts: Option<Vec<&'static str>> = word
            .chars()
            .map(|c| {
                let mut buffer = [0; 4];
                let text: &str = c.encode_utf8(&mut buffer);
                signs
                    .iter()
                    .find(|sign| **sign == text)
                    .copied()
                    .or_else(|| Some(key_part(text, system)).filter(|plain| *plain != "?"))
            })
            .collect();
        wanted.extend(parts?);
    }
    (!wanted.is_empty()).then_some(wanted)
}

/// Why a row stays in a search, and what of it to mark.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// In the name.
    pub name: Option<Range<usize>>,
    /// The parts of these keys (as `shortcut.keys()` gives them).
    pub keys: Vec<(&'static str, Vec<&'static str>)>,
}

/// Matches a name, a group's name (the whole group stays), or keys: every key word in one
/// key of the row.
pub fn find(query: &str, shortcut: &Shortcut) -> Option<Found> {
    find_in(query, shortcut, SYSTEM)
}

pub fn find_in(query: &str, shortcut: &Shortcut, system: System) -> Option<Found> {
    let query = query.trim();
    if query.is_empty() {
        return Some(Found::default());
    }
    let lower = query.to_lowercase();
    let name = shortcut.name();
    let in_name = name
        .to_lowercase()
        .find(&lower)
        .filter(|_| name.len() == name.to_lowercase().len())
        .map(|at| at..at + lower.len());
    let keys: Vec<_> = key_words(query, system)
        .map(|wanted| {
            shortcut
                .shown_keys()
                .into_iter()
                .filter_map(|key| {
                    let parts = parts_in(key, system);
                    wanted
                        .iter()
                        .all(|glyph| parts.contains(glyph))
                        .then(|| (key, wanted.clone()))
                })
                .collect()
        })
        .unwrap_or_default();
    let in_group = shortcut.group.name().to_lowercase().contains(&lower);
    (in_name.is_some() || !keys.is_empty() || in_group).then_some(Found {
        name: in_name,
        keys,
    })
}

#[cfg(test)]
mod tests {
    use super::{Found, Group, Join, SHORTCUTS, System, bound_in, find_in, label_in};

    fn names(query: &str) -> Vec<String> {
        SHORTCUTS
            .iter()
            .filter(|shortcut| find_in(query, shortcut, System::Mac).is_some())
            .map(|shortcut| format!("{:?}: {}", shortcut.group, shortcut.name()))
            .collect()
    }

    #[test]
    fn keys_read_as_macos_writes_them() {
        let shown = |key| label_in(key, System::Mac);
        assert_eq!(shown("cmd-shift-enter"), "⇧⌘↵");
        assert_eq!(shown("shift-alt-f"), "⌥⇧F");
        assert_eq!(shown("ctrl-shift-tab"), "⌃⇧⇥");
        assert_eq!(shown("cmd-shift-]"), "⇧⌘]");
        assert_eq!(shown("ctrl-space"), "⌃Space");
        assert_eq!(shown("cmd-backspace"), "⌘⌫");
        assert_eq!(shown("cmd-,"), "⌘,");
        assert_eq!(shown("cmd--"), "⌘-");
        assert_eq!(shown("delete"), "⌦");
        assert_eq!(shown("cmd-+"), "⌘+");
        assert_eq!(shown("escape"), "Esc");
        assert_eq!(shown("up"), "↑");
        for shortcut in SHORTCUTS {
            for key in shortcut.keys() {
                assert!(!shown(key).contains('?'), "{key}");
            }
        }
    }

    #[test]
    fn every_group_has_rows_in_order() {
        let groups: Vec<Group> = SHORTCUTS.iter().map(|shortcut| shortcut.group).collect();
        let mut sorted = groups.clone();
        sorted.sort_by_key(|group| Group::ALL.iter().position(|other| other == group));
        assert_eq!(
            groups, sorted,
            "rows of a group stay together, groups in order"
        );
        for group in Group::ALL {
            assert!(groups.contains(&group), "{group:?}");
        }
        let tabs = SHORTCUTS
            .iter()
            .find(|shortcut| shortcut.join == Join::To)
            .unwrap();
        assert_eq!(tabs.shown_keys(), ["cmd-1", "cmd-8"]);
    }

    #[test]
    fn a_search_finds_names_words_and_signs() {
        assert_eq!(names("").len(), SHORTCUTS.len());
        assert_eq!(names("run script"), ["Editor: Run Script"]);
        assert_eq!(names("RUN SCRIPT"), ["Editor: Run Script"]);
        for query in ["shift enter", "⇧↵", "⇧ ↵", "shift+return", "↵⇧"] {
            assert_eq!(names(query), ["Editor: Run Script"], "{query}");
        }
        assert_eq!(
            names("tab"),
            [
                "Tabs: New Query Tab",
                "Tabs: Close Tab",
                "Tabs: Next Tab",
                "Tabs: Previous Tab",
                "Tabs: Go to Tab 1–8",
                "Tabs: Go to Last Tab",
                "Visual: Remove Table, Join or Row",
                "Visual: Next Cell",
                "Visual: Previous Cell",
                "History: Open in New Tab",
            ]
        );
        assert_eq!(
            names("esc"),
            [
                "Results: Clear Selection",
                "Visual: Cancel Drag, Clear Selection",
                "Dialogs: Cancel",
                "Lists: Close Menu"
            ]
        );
        assert_eq!(names("cmd a"), ["Results: Select All Rows"]);
        assert_eq!(
            names("cmd c"),
            ["Results: Copy Cells", "SchemaTree: Copy Name"]
        );
        assert_eq!(names("⌘8"), ["Tabs: Go to Tab 1–8"]);
        assert_eq!(names("ctrl space"), ["Editor: Show Suggestions"]);
        assert_eq!(names("option shift f"), ["Editor: Format SQL"]);
        assert!(names("no such thing").is_empty());
        assert!(names("cmd frobnicate").is_empty());
    }

    /// `⌘J` and `⇧⌘J` took no key of the app or of the editor when they came in; this keeps any
    /// later key from taking a place already bound, also once Linux has turned `cmd` into Ctrl.
    #[test]
    fn a_key_is_bound_once_in_a_place() {
        for system in [System::Mac, System::Linux] {
            let mut seen = std::collections::HashSet::new();
            for shortcut in SHORTCUTS {
                for (key, bind) in shortcut.keys {
                    let Some(bind) = bind else { continue };
                    let key: &'static str = bound_in(key, system).leak();
                    let place = bind(key)
                        .predicate()
                        .map(|predicate| predicate.to_string())
                        .unwrap_or_default();
                    assert!(
                        seen.insert((key, place.clone())),
                        "{system:?}: {key} is bound twice in {place:?}"
                    );
                }
            }
        }
        assert_eq!(names("hide results"), ["Results: Hide Results"]);
        assert_eq!(names("⇧⌘J"), ["Results: Maximize Results"]);
    }

    #[test]
    fn a_search_says_what_to_mark() {
        let run_script = SHORTCUTS
            .iter()
            .find(|shortcut| shortcut.name() == "Run Script")
            .unwrap();
        assert_eq!(
            find_in("shift enter", run_script, System::Mac),
            Some(Found {
                name: None,
                keys: vec![("cmd-shift-enter", vec!["⇧", "↵"])],
            })
        );
        assert_eq!(
            find_in("script", run_script, System::Mac),
            Some(Found {
                name: Some(4..10),
                keys: Vec::new(),
            })
        );
        let next = SHORTCUTS
            .iter()
            .find(|shortcut| shortcut.name() == "Next Tab")
            .unwrap();
        assert_eq!(
            find_in("tab", next, System::Mac).unwrap().keys,
            vec![("ctrl-tab", vec!["⇥"])]
        );
    }

    /// Linux binds `cmd` as Ctrl and writes keys in words joined by `+`.
    #[test]
    fn keys_read_as_linux_writes_them() {
        let bound = |key| bound_in(key, System::Linux);
        assert_eq!(bound("cmd-enter"), "ctrl-enter");
        assert_eq!(bound("cmd-shift-]"), "ctrl-shift-]");
        assert_eq!(bound("ctrl-cmd-s"), "ctrl-alt-s");
        assert_eq!(bound("alt-cmd-f"), "ctrl-alt-f");
        assert_eq!(bound("shift-alt-f"), "alt-shift-f");
        assert_eq!(bound("ctrl-tab"), "ctrl-tab");
        assert_eq!(bound("enter"), "enter");
        assert_eq!(bound("cmd-,"), "ctrl-,");
        assert_eq!(bound_in("ctrl-cmd-s", System::Mac), "ctrl-cmd-s");
        let shown = |key| label_in(key, System::Linux);
        assert_eq!(shown("cmd-shift-enter"), "Ctrl+Shift+Enter");
        assert_eq!(shown("shift-alt-f"), "Alt+Shift+F");
        assert_eq!(shown("ctrl-shift-tab"), "Ctrl+Shift+Tab");
        assert_eq!(shown("ctrl-cmd-s"), "Ctrl+Alt+S");
        assert_eq!(shown("ctrl-space"), "Ctrl+Space");
        assert_eq!(shown("cmd-backspace"), "Ctrl+Backspace");
        assert_eq!(shown("cmd-down"), "Ctrl+↓");
        assert_eq!(shown("cmd-["), "Ctrl+[");
        assert_eq!(shown("cmd--"), "Ctrl+-");
        assert_eq!(bound("cmd--"), "ctrl--");
        assert_eq!(shown("escape"), "Esc");
        assert_eq!(shown("space"), "Space");
        for shortcut in SHORTCUTS {
            for key in shortcut.keys() {
                assert!(!shown(key).contains('?'), "{key}");
                assert!(!bound(key).contains("cmd"), "{key}: Super on Linux");
            }
        }
    }

    #[test]
    fn a_search_on_linux_finds_its_words() {
        let names = |query| {
            SHORTCUTS
                .iter()
                .filter(|shortcut| find_in(query, shortcut, System::Linux).is_some())
                .map(|shortcut| format!("{:?}: {}", shortcut.group, shortcut.name()))
                .collect::<Vec<_>>()
        };
        for query in [
            "ctrl shift enter",
            "Ctrl+Shift+Enter",
            "control shift return",
        ] {
            assert_eq!(names(query), ["Editor: Run Script"], "{query}");
        }
        assert_eq!(names("ctrl 8"), ["Tabs: Go to Tab 1–8"]);
        assert_eq!(names("ctrl alt s"), ["General: Hide Sidebar"]);
        assert!(names("⌘8").is_empty(), "no ⌘ on Linux");
        let run_script = SHORTCUTS
            .iter()
            .find(|shortcut| shortcut.name() == "Run Script")
            .unwrap();
        assert_eq!(
            find_in("shift enter", run_script, System::Linux),
            Some(Found {
                name: None,
                keys: vec![("cmd-shift-enter", vec!["Shift", "Enter"])],
            })
        );
    }
}
