//! The menus: commands the app already has, their keys from the table of `shortcuts`. macOS shows
//! them in its menu bar, Linux in a row the window draws; both from [`lists`], so an item runs the
//! same command on both.
//!
//! macOS greys out an item when the place with the focus does not take its command
//! (`Window::is_action_available`); the `disabled` flag of an item is not read. So the window
//! binds a command only while it does something, and an item and its key are on or off
//! together. Words and ✓ change only when the whole bar is set again: the window sets it when
//! [`Shown`] changes.

use gpui_kit::component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use gpui_kit::{Action, App, KeyBinding, Menu, MenuItem, OsAction, SharedString, SystemMenuType};
use rust_i18n::t;

use crate::shortcuts::System;
use crate::{
    AddRow, AutoCommit, CancelRun, CloseTab, Commit, ConnectionName, CopyTables, DeleteAll,
    DeleteConnection, DeleteRow, DisconnectConnection, DuplicateConnection, DuplicateRow,
    EditConnection, ExportResult, ExportTables, Find, FindNext, FindPrevious, FormatSql, HideApp,
    HideOthers, HideResults, ManualCommit, MaximizeResults, Minimize, MoveToFolder, NewConnection,
    NewFolder, NewTab, NextTab, OpenFile, PreviousTab, Quit, RefreshConnection, Rollback,
    RunScript, RunStatement, SaveFile, SaveFileAs, ShowAbout, ShowAll, ShowHistory, ShowReplace,
    ShowSettings, ShowShortcuts, ShowSuggestions, TestConnection, ToggleSidebar, ToggleValuePanel,
    UpdateAll, Zoom,
};

/// What the menus say that follows the window: the words of a few items, the ✓ of the commit
/// mode, and the connection the Connection menu acts on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    pub sidebar_hidden: bool,
    pub results_hidden: bool,
    pub results_maximized: bool,
    pub value_panel_open: bool,
    /// The tab is a file: Save to File… is Save As….
    pub file: bool,
    /// Pipeline of a tab is in front: Run Script is Run to Stage.
    pub to_stage: bool,
    /// The rows Delete Row acts on are all marked to delete: it is Restore Row.
    pub restore_row: bool,
    /// A filter keeps documents out: Update All… is about those that match.
    pub matching: bool,
    pub manual_commit: bool,
    pub connection: Option<SharedString>,
    /// The window fills the screen: Maximize of Linux is Restore.
    pub window_maximized: bool,
}

/// One menu: its name and its lines, top to bottom.
pub struct List {
    pub name: SharedString,
    pub lines: Vec<Line>,
}

pub enum Line {
    Item(Item),
    Rule,
    /// A menu macOS fills: Services.
    Os(SharedString, SystemMenuType),
}

pub struct Item {
    pub name: SharedString,
    pub action: Box<dyn Action>,
    /// The text commands: macOS gives them to the field with the focus itself.
    pub os_action: Option<OsAction>,
    /// The commit modes: ✓ on the mode of the tab.
    pub checked: Option<bool>,
}

impl Item {
    /// The key the row of Linux writes beside the item, as the table of `shortcuts` writes keys;
    /// macOS finds the key of a command itself.
    pub fn key(&self) -> Option<&'static str> {
        match self.os_action {
            Some(OsAction::Undo) => Some("cmd-z"),
            Some(OsAction::Redo) => Some("cmd-shift-z"),
            Some(OsAction::Cut) => Some("cmd-x"),
            Some(OsAction::Copy) => Some("cmd-c"),
            Some(OsAction::Paste) => Some("cmd-v"),
            Some(OsAction::SelectAll) => Some("cmd-a"),
            None => crate::shortcuts::key_of(self.action.as_ref()),
        }
    }

    /// The name of the connection, at the head of the Connection menu.
    pub fn is_heading(&self) -> bool {
        self.action.partial_eq(&ConnectionName)
    }
}

/// The app's own commands of the querydo menu, and the bar until the window sets its own.
pub fn init(cx: &mut App) {
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.set_menus(menus(&Shown::default()));
}

/// The keys the menu shows for Run, Run Script, Next Tab and Previous Tab. GPUI gives an item
/// the key of its command's first binding by name, and macOS shows the names "enter" and
/// "tab" as words (and GPUI reads "\r" and "\t" as spaces between keys); these come before
/// the table and name the glyphs the app shows for those keys. No typed key has these names,
/// so they never change what a key does.
pub fn key_labels() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("cmd-↵", RunStatement, None),
        KeyBinding::new("cmd-shift-↵", RunScript, None),
        KeyBinding::new("ctrl-⇥", NextTab, None),
        KeyBinding::new("ctrl-shift-⇥", PreviousTab, None),
    ]
}

/// The menu bar of macOS. macOS adds the items it owns to Edit, View, Window and Help, by those
/// names: Writing Tools, Start Dictation…, Enter Full Screen, Fill, Center.
pub fn menus(shown: &Shown) -> Vec<Menu> {
    lists(shown, System::Mac)
        .into_iter()
        .map(|list| {
            Menu::new(list.name).items(list.lines.into_iter().map(|line| match line {
                Line::Item(item) => MenuItem::Action {
                    name: item.name,
                    action: item.action,
                    os_action: item.os_action,
                    checked: item.checked.unwrap_or(false),
                    disabled: false,
                },
                Line::Rule => MenuItem::separator(),
                Line::Os(name, kind) => MenuItem::os_submenu(name, kind),
            }))
        })
        .collect()
}

/// The menus of `system`. Linux has no querydo menu: About, Settings… and Quit end Help, Edit and
/// File, and the items only macOS has are left out.
pub fn lists(shown: &Shown, system: System) -> Vec<List> {
    let mac = system == System::Mac;
    let entry = |key: &str, action: &dyn Action, os_action: Option<OsAction>| {
        Line::Item(Item {
            name: t!(key).into(),
            action: action.boxed_clone(),
            os_action,
            checked: None,
        })
    };
    let item = |key: &str, action: &dyn Action| entry(key, action, None);
    let text_item = |key: &str, action: &dyn Action, os: OsAction| entry(key, action, Some(os));
    let checked = |key: &str, action: &dyn Action, on: bool| {
        Line::Item(Item {
            name: t!(key).into(),
            action: action.boxed_clone(),
            os_action: None,
            checked: Some(on),
        })
    };
    let pick = |on: bool, yes: &str, no: &str| if on { yes.to_owned() } else { no.to_owned() };
    let connection = shown
        .connection
        .clone()
        .unwrap_or_else(|| t!("menu_bar.no_connection").into());
    let list = |key: &str, lines: Vec<Line>| List {
        name: t!(key).into(),
        lines,
    };
    let only = |on: bool, lines: Vec<Line>| if on { lines } else { Vec::new() };
    let chain = |lines: Vec<Line>, more: Vec<Line>| -> Vec<Line> {
        lines.into_iter().chain(more).collect()
    };

    let mut lists = Vec::new();
    if mac {
        lists.push(list(
            "menu_bar.app",
            vec![
                item("menu_bar.about", &ShowAbout),
                Line::Rule,
                item("menu_bar.settings", &ShowSettings),
                Line::Rule,
                Line::Os(t!("menu_bar.services").into(), SystemMenuType::Services),
                Line::Rule,
                item("menu_bar.hide", &HideApp),
                item("menu_bar.hide_others", &HideOthers),
                item("menu_bar.show_all", &ShowAll),
                Line::Rule,
                item("menu_bar.quit", &Quit),
            ],
        ));
    }
    lists.push(list(
        "menu_bar.file",
        chain(
            vec![
                item("menu_bar.new_tab", &NewTab),
                item("menu_bar.new_connection", &NewConnection),
                item("menu_bar.new_folder", &NewFolder),
                Line::Rule,
                item("menu_bar.open_file", &OpenFile),
                Line::Rule,
                item("menu_bar.save", &SaveFile),
                item(
                    &pick(shown.file, "menu_bar.save_as", "menu_bar.save_to_file"),
                    &SaveFileAs,
                ),
                item("menu_bar.export", &ExportResult),
                item("menu_bar.export_tables", &ExportTables),
                item("menu_bar.copy_tables", &CopyTables),
                Line::Rule,
                item("menu_bar.close_tab", &CloseTab),
            ],
            only(!mac, vec![Line::Rule, item("menu_bar.quit", &Quit)]),
        ),
    ));
    lists.push(list(
        "menu_bar.edit",
        chain(
            vec![
                text_item("menu_bar.undo", &Undo, OsAction::Undo),
                text_item("menu_bar.redo", &Redo, OsAction::Redo),
                Line::Rule,
                text_item("menu_bar.cut", &Cut, OsAction::Cut),
                text_item("menu_bar.copy", &Copy, OsAction::Copy),
                text_item("menu_bar.paste", &Paste, OsAction::Paste),
                text_item("menu_bar.select_all", &SelectAll, OsAction::SelectAll),
                Line::Rule,
                item("menu_bar.add_row", &AddRow),
                item("menu_bar.duplicate_row", &DuplicateRow),
                item(
                    &pick(
                        shown.restore_row,
                        "menu_bar.restore_row",
                        "menu_bar.delete_row",
                    ),
                    &DeleteRow,
                ),
                Line::Rule,
                item(
                    &pick(shown.matching, "bulk.update_matching", "bulk.update_all"),
                    &UpdateAll,
                ),
                item(
                    &pick(shown.matching, "bulk.delete_matching", "bulk.delete_all"),
                    &DeleteAll,
                ),
                Line::Rule,
                item("menu_bar.find", &Find),
                item("menu_bar.find_next", &FindNext),
                item("menu_bar.find_previous", &FindPrevious),
                item("menu_bar.replace", &ShowReplace),
                Line::Rule,
                item("menu_bar.format_sql", &FormatSql),
            ],
            only(
                !mac,
                vec![Line::Rule, item("menu_bar.settings", &ShowSettings)],
            ),
        ),
    ));
    lists.push(list(
        "menu_bar.view",
        vec![
            item(
                &pick(
                    shown.sidebar_hidden,
                    "menu_bar.show_sidebar",
                    "menu_bar.hide_sidebar",
                ),
                &ToggleSidebar,
            ),
            Line::Rule,
            item(
                &pick(
                    shown.results_hidden,
                    "menu_bar.show_results",
                    "menu_bar.hide_results",
                ),
                &HideResults,
            ),
            item(
                &pick(
                    shown.results_maximized,
                    "menu_bar.restore_results",
                    "menu_bar.maximize_results",
                ),
                &MaximizeResults,
            ),
            item(
                &pick(
                    shown.value_panel_open,
                    "menu_bar.hide_value_panel",
                    "menu_bar.show_value_panel",
                ),
                &ToggleValuePanel,
            ),
            Line::Rule,
            item("menu_bar.history", &ShowHistory),
        ],
    ));
    lists.push(list(
        "menu_bar.query",
        vec![
            item("menu_bar.run", &RunStatement),
            item(
                &pick(
                    shown.to_stage,
                    "pipeline.run_to_stage",
                    "menu_bar.run_script",
                ),
                &RunScript,
            ),
            item("menu_bar.cancel", &CancelRun),
            Line::Rule,
            item("menu_bar.show_suggestions", &ShowSuggestions),
            Line::Rule,
            checked("menu_bar.auto_commit", &AutoCommit, !shown.manual_commit),
            checked("menu_bar.manual_commit", &ManualCommit, shown.manual_commit),
            Line::Rule,
            item("menu_bar.commit", &Commit),
            item("menu_bar.rollback", &Rollback),
        ],
    ));
    lists.push(list(
        "menu_bar.connection",
        vec![
            // Nothing takes this command: the name shows greyed out, as a heading.
            Line::Item(Item {
                name: connection,
                action: Box::new(ConnectionName),
                os_action: None,
                checked: None,
            }),
            Line::Rule,
            item("menu_bar.test", &TestConnection),
            item("menu_bar.refresh", &RefreshConnection),
            item("menu_bar.disconnect", &DisconnectConnection),
            Line::Rule,
            item("menu_bar.edit_connection", &EditConnection),
            item("menu_bar.duplicate", &DuplicateConnection),
            item("menu_bar.move_to_folder", &MoveToFolder),
            Line::Rule,
            item("menu_bar.delete_connection", &DeleteConnection),
        ],
    ));
    let zoom = match (mac, shown.window_maximized) {
        (true, _) => "menu_bar.zoom",
        (false, false) => "menu_bar.maximize",
        (false, true) => "menu_bar.restore",
    };
    lists.push(list(
        "menu_bar.window",
        vec![
            item("menu_bar.minimize", &Minimize),
            item(zoom, &Zoom),
            Line::Rule,
            item("menu_bar.next_tab", &NextTab),
            item("menu_bar.previous_tab", &PreviousTab),
        ],
    ));
    lists.push(list(
        "menu_bar.help",
        chain(
            vec![item("menu_bar.shortcuts", &ShowShortcuts)],
            only(!mac, vec![Line::Rule, item("menu_bar.about", &ShowAbout)]),
        ),
    ));
    lists
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{Line, List, Shown, lists};
    use crate::shortcuts::{System, label_in};

    /// Each menu, an item a line: `Name Ctrl+T`, `✓ ` before a checked item, `---` for a line.
    fn written(lists: &[List], system: System) -> Vec<(String, Vec<String>)> {
        lists
            .iter()
            .map(|list| {
                let lines = list
                    .lines
                    .iter()
                    .map(|line| match line {
                        Line::Rule => "---".to_owned(),
                        Line::Os(name, _) => format!("{name} ›"),
                        Line::Item(item) => {
                            let check = if item.checked == Some(true) {
                                "✓ "
                            } else {
                                ""
                            };
                            match item.key() {
                                Some(key) => {
                                    format!("{check}{} {}", item.name, label_in(key, system))
                                }
                                None => format!("{check}{}", item.name),
                            }
                        }
                    })
                    .collect();
                (list.name.to_string(), lines)
            })
            .collect()
    }

    fn actions(lists: &[List]) -> BTreeSet<&'static str> {
        lists
            .iter()
            .flat_map(|list| &list.lines)
            .filter_map(|line| match line {
                Line::Item(item) => Some(item.action.name()),
                _ => None,
            })
            .collect()
    }

    /// Seven menus; Quit, Settings… and About end File, Edit and Help; keys as Linux writes them,
    /// from the one table.
    #[test]
    fn the_seven_menus_of_linux() {
        let shown = Shown {
            connection: Some("shop-dev".into()),
            ..Shown::default()
        };
        let menus = written(&lists(&shown, System::Linux), System::Linux);
        let expected: Vec<(&str, Vec<&str>)> = vec![
            (
                "File",
                vec![
                    "New Query Tab Ctrl+T",
                    "New Connection… Ctrl+N",
                    "New Folder",
                    "---",
                    "Open File… Ctrl+O",
                    "---",
                    "Save Ctrl+S",
                    "Save to File… Ctrl+Shift+S",
                    "Export Result… Ctrl+Shift+E",
                    "Export Tables…",
                    "Copy Tables To…",
                    "---",
                    "Close Tab Ctrl+W",
                    "---",
                    "Quit querydo Ctrl+Q",
                ],
            ),
            (
                "Edit",
                vec![
                    "Undo Ctrl+Z",
                    "Redo Ctrl+Shift+Z",
                    "---",
                    "Cut Ctrl+X",
                    "Copy Ctrl+C",
                    "Paste Ctrl+V",
                    "Select All Ctrl+A",
                    "---",
                    "Add Row Ctrl+Alt+I",
                    "Duplicate Row Ctrl+D",
                    "Delete Row Ctrl+Backspace",
                    "---",
                    "Update All Documents…",
                    "Delete All Documents…",
                    "---",
                    "Find… Ctrl+F",
                    "Find Next Ctrl+G",
                    "Find Previous Ctrl+Shift+G",
                    "Replace… Ctrl+Alt+F",
                    "---",
                    "Format SQL Alt+Shift+F",
                    "---",
                    "Settings… Ctrl+,",
                ],
            ),
            (
                "View",
                vec![
                    "Hide Sidebar Ctrl+Alt+S",
                    "---",
                    "Hide Results Ctrl+J",
                    "Maximize Results Ctrl+Shift+J",
                    "Show Value Panel",
                    "---",
                    "History Ctrl+Y",
                ],
            ),
            (
                "Query",
                vec![
                    "Run Ctrl+Enter",
                    "Run Script Ctrl+Shift+Enter",
                    "Cancel Ctrl+.",
                    "---",
                    "Show Suggestions Ctrl+I",
                    "---",
                    "✓ Auto-commit",
                    "Manual Commit",
                    "---",
                    "Commit",
                    "Rollback",
                ],
            ),
            (
                "Connection",
                vec![
                    "shop-dev",
                    "---",
                    "Test Connection",
                    "Refresh Ctrl+R",
                    "Disconnect",
                    "---",
                    "Edit Connection…",
                    "Duplicate",
                    "Move to Folder…",
                    "---",
                    "Delete Connection…",
                ],
            ),
            (
                "Window",
                vec![
                    "Minimize Ctrl+M",
                    "Maximize",
                    "---",
                    "Next Tab Ctrl+Tab",
                    "Previous Tab Ctrl+Shift+Tab",
                ],
            ),
            ("Help", vec!["Keyboard Shortcuts", "---", "About querydo"]),
        ];
        let expected: Vec<(String, Vec<String>)> = expected
            .into_iter()
            .map(|(name, lines)| {
                (
                    name.to_owned(),
                    lines.into_iter().map(str::to_owned).collect(),
                )
            })
            .collect();
        assert_eq!(menus, expected);
    }

    /// Every item of Linux runs a command of the bar of macOS; Linux leaves out only what macOS
    /// alone has.
    #[test]
    fn linux_runs_the_commands_of_macos() {
        let shown = Shown::default();
        let mac = actions(&lists(&shown, System::Mac));
        let linux = actions(&lists(&shown, System::Linux));
        let only_mac: Vec<_> = mac.difference(&linux).copied().collect();
        assert_eq!(
            only_mac,
            [
                "querydo::HideApp",
                "querydo::HideOthers",
                "querydo::ShowAll"
            ]
        );
        assert!(linux.is_subset(&mac));
        assert!(
            lists(&shown, System::Linux)
                .iter()
                .flat_map(|list| &list.lines)
                .all(|line| !matches!(line, Line::Os(..))),
            "no Services"
        );
    }

    /// Zoom is Maximize on Linux, Restore while the window fills the screen; macOS keeps Zoom.
    #[test]
    fn maximize_says_what_it_does() {
        let window = |system, window_maximized| {
            let shown = Shown {
                window_maximized,
                ..Shown::default()
            };
            written(&lists(&shown, system), system)
                .into_iter()
                .find(|(name, _)| name == "Window")
                .unwrap()
                .1[1]
                .clone()
        };
        assert_eq!(window(System::Linux, false), "Maximize");
        assert_eq!(window(System::Linux, true), "Restore");
        assert_eq!(window(System::Mac, true), "Zoom");
    }

    /// The first letters of the names, which Alt underlines, are all different.
    #[test]
    fn every_menu_has_its_own_letter() {
        let letters: Vec<char> = lists(&Shown::default(), System::Linux)
            .iter()
            .map(|list| list.name.chars().next().unwrap())
            .collect();
        assert_eq!(letters, ['F', 'E', 'V', 'Q', 'C', 'W', 'H']);
    }
}
