//! The menu bar of macOS: eight menus, keys from the one table, items greyed out where their
//! command does nothing (the window binds a command only then), words that follow the window, and
//! the Connection menu on the connection of the place with the focus. SQLite files in the temp
//! directory.
#![cfg(target_os = "macos")]

use gpui_kit::component::input;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    Action, AnyWindowHandle, App, Focusable as _, KeyBinding, NoAction, OwnedMenuItem,
    TestAppContext, Window,
};
use qd_core::{ConnectionConfig, FilterField};
use qd_desktop::shortcuts::{self, SHORTCUTS};
use qd_desktop::{
    AddRow, AutoCommit, CancelRun, CloseTab, Commit, ConnectionName, DeleteConnection, DeleteRow,
    DisconnectConnection, DuplicateConnection, DuplicateRow, EditConnection, ExportResult,
    ExportTables, Find, FindNext, FindPrevious, FormatSql, HideResults, ManualCommit,
    MaximizeResults, Minimize, MoveToFolder, NewConnection, NewFolder, NewTab, NextTab, OpenFile,
    PreviousTab, Quit, RefreshConnection, Rollback, RunScript, RunStatement, SaveFile, SaveFileAs,
    ShowAbout, ShowHistory, ShowReplace, ShowSettings, ShowShortcuts, ShowSuggestions,
    TestConnection, ToggleSidebar, ToggleValuePanel, Zoom,
};
use qd_store::{AddOptions, Environment, EnvironmentColor, EnvironmentId, Prompt, Safety};

#[allow(dead_code)]
mod common;

use common::*;

/// The menus as the app set them last: each item as `name ⌘K`, its key as the menu shows it
/// (the first binding of its command, as GPUI picks it), `✓` before a checked item, `---`
/// for a separator, `›` after a menu macOS fills.
fn menus(cx: &mut TestAppContext) -> Vec<(String, Vec<String>)> {
    cx.update(|cx| {
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        cx.get_menus()
            .expect("the test platform keeps the menus")
            .into_iter()
            .map(|menu| {
                let items = menu
                    .items
                    .iter()
                    .map(|item| match item {
                        OwnedMenuItem::Separator => "---".to_owned(),
                        OwnedMenuItem::SystemMenu(os) => format!("{} ›", os.name),
                        OwnedMenuItem::Submenu(menu) => format!("{} ›", menu.name),
                        OwnedMenuItem::Action {
                            name,
                            action,
                            checked,
                            ..
                        } => {
                            let binding = keymap
                                .bindings_for_action(action.as_ref())
                                .find(|binding| binding.predicate().is_none())
                                .or_else(|| keymap.bindings_for_action(action.as_ref()).next());
                            let key = binding
                                .filter(|binding| binding.keystrokes().len() == 1)
                                .map(|binding| match binding.keystrokes()[0].key() {
                                    // GPUI hands these names to macOS, which shows the word.
                                    word @ ("enter" | "tab") => format!("<{word}>"),
                                    _ => glyphs(&format!("{:?}", binding.keystrokes())),
                                });
                            let check = if *checked { "✓ " } else { "" };
                            match key {
                                Some(key) => format!("{check}{name} {key}"),
                                None => format!("{check}{name}"),
                            }
                        }
                    })
                    .collect();
                (menu.name.to_string(), items)
            })
            .collect()
    })
}

/// A key as `shortcuts::glyphs` writes it, found by its keystrokes among the keys of the
/// table and of the text fields; `↵` and `⇥` are the labels of enter and tab.
fn glyphs(keystrokes: &str) -> String {
    let keystrokes = keystrokes
        .replace(r#""↵""#, r#""enter""#)
        .replace(r#""⇥""#, r#""tab""#);
    let text_keys = ["cmd-z", "cmd-shift-z", "cmd-x", "cmd-c", "cmd-v", "cmd-a"];
    SHORTCUTS
        .iter()
        .flat_map(|shortcut| shortcut.keys())
        .chain(text_keys)
        .find(|key| {
            format!("{:?}", KeyBinding::new(key, NoAction, None).keystrokes()) == keystrokes
        })
        .map(shortcuts::label)
        .unwrap_or_else(|| panic!("{keystrokes} is in no table"))
}

fn menu(cx: &mut TestAppContext, name: &str) -> Vec<String> {
    menus(cx)
        .into_iter()
        .find(|(shown, _)| shown == name)
        .map(|(_, items)| items)
        .unwrap_or_else(|| panic!("no menu {name}"))
}

/// Whether the menu item of `action` is on: macOS asks the window this.
fn on(window: &mut Window, action: &dyn Action, cx: &mut App) -> bool {
    window.render_frame(cx);
    window.is_action_available(action, cx)
}

fn assert_on(window: &mut Window, actions: &[&dyn Action], cx: &mut App) {
    for action in actions {
        assert!(on(window, *action, cx), "{} is greyed out", action.name());
    }
}

fn assert_off(window: &mut Window, actions: &[&dyn Action], cx: &mut App) {
    for action in actions {
        assert!(!on(window, *action, cx), "{} is on", action.name());
    }
}

/// An item chosen in the menu bar: GPUI dispatches its command once the update ends, at the
/// place with the focus.
fn choose(cx: &mut TestAppContext, window: AnyWindowHandle, action: &dyn Action) {
    act(cx, window, |window, cx| {
        window.dispatch_action(action.boxed_clone(), cx)
    });
}

fn focus_editor(window: &mut Window, cx: &mut App) {
    let editor = main_window(window, cx)
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor");
    editor.update(cx, |editor, cx| editor.focus(window, cx));
    window.render_frame(cx);
}

fn sqlite_url(name: &str) -> String {
    format!("sqlite://{}", sqlite_file(name).display())
}

/// Connections `keep` and `scratch` on two SQLite files holding `t`, and a window.
async fn two_connections(
    cx: &mut TestAppContext,
    environment: Option<Environment>,
) -> AnyWindowHandle {
    let saved = store(&[]);
    let environment = environment.map(|environment| {
        saved.store.add_environment(&environment).unwrap();
        environment.id
    });
    for name in ["keep", "scratch"] {
        let url = sqlite_url(&format!("menu-{name}.sqlite"));
        build(
            &url,
            "create table t(x integer); insert into t values (1), (2);",
        );
        let (config, _) = ConnectionConfig::from_url(&url).unwrap();
        saved
            .store
            .add(
                name,
                &config,
                AddOptions {
                    environment,
                    ..AddOptions::default()
                },
                None,
                Prompt::Never,
            )
            .unwrap();
    }
    let window = open(cx, &saved);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(1)).is_some()
    })
    .await;
    window
}

/// Manual commit, no question before dangerous statements.
fn desk() -> Environment {
    Environment {
        id: EnvironmentId::new(),
        name: "Desk".into(),
        label: "Desk".into(),
        color: EnvironmentColor::Amber,
        read_only: false,
        safety: Safety {
            confirm: false,
            manual_commit: true,
            idle_close: None,
            idle_rollback: None,
        },
    }
}

fn run(window: &mut Window, text: &str, cx: &mut App) {
    keys(window, &["cmd-a"], cx);
    type_text(window, text, cx);
    keys(window, &["cmd-enter"], cx);
}

/// The eight menus, their items in order and the keys beside them. The items macOS adds (Writing
/// Tools, Enter Full Screen, Fill…) are not declared.
#[gpui_kit::test]
async fn the_eight_menus_and_their_keys(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    act(cx, window, |_, _| {});
    let menus = menus(cx);
    let names: Vec<&str> = menus.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "querydo",
            "File",
            "Edit",
            "View",
            "Query",
            "Connection",
            "Window",
            "Help"
        ]
    );
    let items = |name: &str| {
        menus
            .iter()
            .find(|(shown, _)| shown == name)
            .map(|(_, items)| items.join(" | "))
            .unwrap()
    };
    assert_eq!(
        items("querydo"),
        "About querydo | --- | Settings… ⌘, | --- | Services › | --- | Hide querydo ⌘H \
         | Hide Others ⌥⌘H | Show All | --- | Quit querydo ⌘Q"
    );
    assert_eq!(
        items("File"),
        "New Query Tab ⌘T | New Connection… ⌘N | New Folder | --- | Open File… ⌘O | --- \
         | Save ⌘S \
         | Save to File… ⇧⌘S | Export Result… ⇧⌘E | Export Tables… \
         | Copy Tables To… | --- \
         | Close Tab ⌘W"
    );
    assert_eq!(
        items("Edit"),
        "Undo ⌘Z | Redo ⇧⌘Z | --- | Cut ⌘X | Copy ⌘C | Paste ⌘V | Select All ⌘A | --- \
         | Add Row ⌥⌘I | Duplicate Row ⌘D | Delete Row ⌘⌫ | --- \
         | Update All Documents… | Delete All Documents… | --- \
         | Find… ⌘F | Find Next ⌘G | Find Previous ⇧⌘G | Replace… ⌥⌘F | --- | Format SQL ⌥⇧F"
    );
    assert_eq!(
        items("View"),
        "Hide Sidebar ⌃⌘S | --- | Hide Results ⌘J | Maximize Results ⇧⌘J | Show Value Panel \
         | --- | History ⌘Y"
    );
    assert_eq!(
        items("Query"),
        "Run ⌘↵ | Run Script ⇧⌘↵ | Cancel ⌘. | --- | Show Suggestions ⌘I | --- \
         | ✓ Auto-commit | Manual Commit | --- | Commit | Rollback"
    );
    assert_eq!(
        items("Connection"),
        "No Connection | --- | Test Connection | Refresh ⌘R | Disconnect | --- \
         | Edit Connection… | Duplicate | Move to Folder… | --- | Delete Connection…"
    );
    assert_eq!(
        items("Window"),
        "Minimize ⌘M | Zoom | --- | Next Tab ⌃⇥ | Previous Tab ⌃⇧⇥"
    );
    assert_eq!(items("Help"), "Keyboard Shortcuts");
}

/// Show and Hide, Maximize and Restore follow the window; so does the ✓ of the commit mode.
#[gpui_kit::test]
async fn the_words_follow_the_window(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    for action in [
        &ToggleSidebar as &dyn Action,
        &HideResults,
        &ToggleValuePanel,
    ] {
        choose(cx, window, action);
    }
    act(cx, window, |window, _| assert!(!shows(window, "sidebar")));
    let view = menu(cx, "View");
    assert_eq!(view[0], "Show Sidebar ⌃⌘S");
    assert_eq!(view[2], "Show Results ⌘J");
    assert_eq!(view[4], "Hide Value Panel");

    choose(cx, window, &MaximizeResults);
    act(cx, window, |window, cx| {
        // The key does what the item does.
        keys(window, &["ctrl-cmd-s"], cx);
        assert!(shows(window, "sidebar"));
    });
    let view = menu(cx, "View");
    assert_eq!(view[0], "Hide Sidebar ⌃⌘S");
    assert_eq!(view[2], "Hide Results ⌘J");
    assert_eq!(view[3], "Restore Results ⇧⌘J");
}

/// An item is greyed out where its command does nothing: a dialog is open, nothing was searched,
/// one tab, no connection, nothing runs.
#[gpui_kit::test]
async fn items_grey_out_where_they_do_nothing(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    act(cx, window, |window, cx| {
        assert_on(
            window,
            &[
                &NewTab,
                &NewConnection,
                &OpenFile,
                &SaveFile,
                &SaveFileAs,
                &CloseTab,
                &input::Undo,
                &input::Cut,
                &input::Copy,
                &input::Paste,
                &input::SelectAll,
                &Find,
                &ShowReplace,
                &FormatSql,
                &ToggleSidebar,
                &HideResults,
                &MaximizeResults,
                &ToggleValuePanel,
                &ShowHistory,
                // With no connection, Run opens New Connection.
                &RunStatement,
                &RunScript,
                &ShowSuggestions,
                &Minimize,
                &Zoom,
                &ShowAbout,
                &ShowSettings,
                &ShowShortcuts,
                &Quit,
            ],
            cx,
        );
        assert_off(
            window,
            &[
                &ExportResult,
                &ExportTables,
                &FindNext,
                &FindPrevious,
                &CancelRun,
                &AutoCommit,
                &ManualCommit,
                &Commit,
                &Rollback,
                &TestConnection,
                &RefreshConnection,
                &DisconnectConnection,
                &EditConnection,
                &DuplicateConnection,
                &MoveToFolder,
                &DeleteConnection,
                &ConnectionName,
                &NextTab,
                &PreviousTab,
            ],
            cx,
        );

        keys(window, &["cmd-f"], cx);
        type_text(window, "x", cx);
        assert_on(window, &[&FindNext, &FindPrevious], cx);
        keys(window, &["cmd-t"], cx);
        assert_on(window, &[&NextTab, &PreviousTab], cx);
    });

    // Behind a dialog, only what the dialog takes, Minimize and Quit (and About).
    choose(cx, window, &ShowAbout);
    act(cx, window, |window, cx| {
        assert!(shows(window, "about-dialog"));
        assert_off(
            window,
            &[
                &ShowAbout,
                &ShowSettings,
                &NewTab,
                &NewConnection,
                &SaveFile,
                &RunStatement,
                &ToggleSidebar,
                &ShowHistory,
                &NextTab,
                &Zoom,
                &input::Paste,
                &NewFolder,
            ],
            cx,
        );
        assert_on(window, &[&Minimize, &Quit], cx);
        window.click("about-ok", cx);
        window.render_frame(cx);
        assert_on(window, &[&NewTab, &RunStatement, &ShowAbout], cx);
    });
}

/// The Connection menu acts on the tab's connection from the editor and the grid, on the row picked
/// from the tree, and names it first. Disconnect is greyed out while not connected. In the grid,
/// Copy, Select All and Undo are the grid's; Cut and Paste are off.
#[gpui_kit::test]
async fn the_connection_menu_follows_the_focus(cx: &mut TestAppContext) {
    let window = two_connections(cx, None).await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| run(window, "select * from t", cx));
    run_ended(cx, window).await;
    settle(cx, window, "keep to count as connected", |window, _| {
        label(window, ("connection-mark", 0usize)).starts_with("Connected")
    })
    .await;
    act(cx, window, |window, cx| {
        focus_editor(window, cx);
        assert_on(
            window,
            &[
                &TestConnection,
                &RefreshConnection,
                &DisconnectConnection,
                &EditConnection,
                &DuplicateConnection,
                &MoveToFolder,
                &DeleteConnection,
                &ExportResult,
                &ExportTables,
                &NewFolder,
            ],
            cx,
        );
        assert_off(window, &[&ConnectionName], cx);
    });
    assert_eq!(menu(cx, "Connection")[0], "keep");

    act(cx, window, |window, cx| {
        window.click(cell(0, 1), cx);
        window.render_frame(cx);
        assert_on(
            window,
            &[&input::Copy, &input::SelectAll, &TestConnection],
            cx,
        );
        assert_off(window, &[&input::Cut, &input::Paste, &input::Undo], cx);
        assert_off(window, &[&AddRow, &DuplicateRow, &DeleteRow], cx);
    });
    choose(cx, window, &input::Copy);
    assert_eq!(clipboard(cx), "1", "Copy of the Edit menu copies the cell");
    assert_eq!(menu(cx, "Connection")[0], "keep");

    act(cx, window, |window, cx| {
        window.click(row(1), cx);
        window.render_frame(cx);
        assert_on(
            window,
            &[
                &TestConnection,
                &EditConnection,
                &RefreshConnection,
                &input::Copy,
            ],
            cx,
        );
        assert_off(window, &[&DisconnectConnection, &input::Paste], cx);
    });
    choose(cx, window, &TestConnection);
    assert_eq!(menu(cx, "Connection")[0], "scratch");
    label_starting(cx, window, "status-message", "scratch: ").await;

    act(cx, window, focus_editor);
    choose(cx, window, &TestConnection);
    assert_eq!(menu(cx, "Connection")[0], "keep");
    label_starting(cx, window, "status-message", "keep: ").await;

    // Disconnect of the menu disconnects the tab's connection, as the tree's does.
    choose(cx, window, &DisconnectConnection);
    settle(cx, window, "keep to disconnect", |window, cx| {
        window.render_frame(cx);
        !window.is_action_available(&DisconnectConnection, cx)
    })
    .await;
}

/// Commit and Rollback are on while a transaction is open; the ✓ is at the tab's mode, and
/// Auto-commit and Manual Commit change it.
#[gpui_kit::test]
async fn commit_and_rollback_follow_the_transaction(cx: &mut TestAppContext) {
    let window = two_connections(cx, Some(desk())).await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    let query = menu(cx, "Query");
    assert_eq!(query[6], "Auto-commit");
    assert_eq!(query[7], "✓ Manual Commit");
    act(cx, window, |window, cx| {
        assert_on(window, &[&AutoCommit, &ManualCommit], cx);
        assert_off(window, &[&Commit, &Rollback], cx);
        run(window, "insert into t values (3);", cx);
    });
    run_ended(cx, window).await;
    label_starting(cx, window, "status-transaction", "Transaction open").await;
    act(cx, window, |window, cx| {
        assert_on(window, &[&Commit, &Rollback], cx);
    });
    choose(cx, window, &Commit);
    label_starting(cx, window, "status-transaction", "No open transaction").await;
    act(cx, window, |window, cx| {
        assert_off(window, &[&Commit, &Rollback], cx);
    });
    // Off while the commit ends.
    settle(cx, window, "Auto-commit to be on", |window, cx| {
        on(window, &AutoCommit, cx)
    })
    .await;
    choose(cx, window, &AutoCommit);
    act(cx, window, |window, _| {
        assert_eq!(label(window, "status-mode"), "Auto-commit");
    });
    let query = menu(cx, "Query");
    assert_eq!(query[6], "✓ Auto-commit");
    assert_eq!(query[7], "Manual Commit");
}

/// In a table tab, Run reads the table again and Show Suggestions works in WHERE and ORDER BY, as
/// their keys do; Run Script runs at Properties only. Save, Format SQL and the layout of the
/// results are a query tab's.
#[gpui_kit::test]
async fn a_table_tab_keeps_what_its_keys_do(cx: &mut TestAppContext) {
    let window = two_connections(cx, None).await;
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["keep"]);
        window.click(("tree-toggle", ix), cx);
    });
    settle(cx, window, "the table", |window, cx| {
        find(window, cx, &["keep", "main", "t"]).is_some()
    })
    .await;
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["keep", "main", "t"]);
        window.double_click(("tree-row", ix), cx);
    });
    label_starting(cx, window, "result-rows", "2 rows").await;
    act(cx, window, |window, cx| {
        focus_editor(window, cx);
        assert_on(window, &[&RunStatement, &ToggleValuePanel, &Find], cx);
        assert_off(
            window,
            &[
                &RunScript,
                &ShowSuggestions,
                &SaveFile,
                &SaveFileAs,
                &FormatSql,
                &HideResults,
                &MaximizeResults,
            ],
            cx,
        );
        let field = main_window(window, cx)
            .read(cx)
            .active_table(cx)
            .unwrap()
            .read(cx)
            .table()
            .unwrap()
            .field(FilterField::Where)
            .editor
            .clone();
        field.update(cx, |field, cx| field.focus(window, cx));
        assert_on(window, &[&ShowSuggestions, &RunStatement], cx);

        window.click("page-properties", cx);
        window.render_frame(cx);
        assert_on(window, &[&RunStatement, &RunScript], cx);
        assert_off(window, &[&ToggleValuePanel], cx);
    });
}

/// The focus never goes nowhere. The tree hidden with the focus in it gives it to the editor; a
/// focus that went away goes to the editor too, so Run stays on.
#[gpui_kit::test]
async fn the_window_always_has_the_focus(cx: &mut TestAppContext) {
    let window = two_connections(cx, None).await;
    act(cx, window, |window, cx| {
        window.click(row(1), cx);
        window.render_frame(cx);
        let tree = main_window(window, cx)
            .read(cx)
            .sidebar()
            .read(cx)
            .focus_handle()
            .clone();
        assert!(tree.is_focused(window));
    });
    choose(cx, window, &ToggleSidebar);
    act(cx, window, |window, cx| {
        let editor = main_window(window, cx)
            .read(cx)
            .active_editor(cx)
            .expect("the tab has an editor");
        assert!(editor.focus_handle(cx).is_focused(window));
        assert_on(window, &[&RunStatement, &ToggleSidebar], cx);

        let nowhere = cx.focus_handle();
        window.focus(&nowhere, cx);
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(editor.focus_handle(cx).is_focused(window));
        assert_on(window, &[&RunStatement, &input::Paste], cx);
    });
}

/// Keyboard Shortcuts of the Help menu opens Settings at its page.
#[gpui_kit::test]
async fn keyboard_shortcuts_opens_its_page(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    choose(cx, window, &ShowShortcuts);
    settle(cx, window, "Settings", |window, _| {
        shows(window, "settings-dialog")
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(
            window.find(("settings-page", 2usize)).selected(),
            Some(true)
        );
        assert!(shows(window, "keys-search"));
    });
}

/// Add Row, Duplicate Row and Delete Row are on in the grid of a result that can be edited and off
/// in the editor; Delete Row reads Restore Row on a row marked to delete.
#[gpui_kit::test]
async fn the_row_items_follow_the_grid(cx: &mut TestAppContext) {
    let url = sqlite_url("menu-rows.sqlite");
    build(
        &url,
        "create table o(id integer primary key, s text); insert into o values (1, 'a'), (2, 'b');",
    );
    let saved = store(&[("shop", &url)]);
    let window = open(cx, &saved);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    act(cx, window, |window, cx| {
        run(window, "select * from o order by id", cx)
    });
    run_ended(cx, window).await;
    label_starting(cx, window, "edit-state", "main.o · editable").await;
    act(cx, window, |window, cx| {
        focus_editor(window, cx);
        assert_off(window, &[&AddRow, &DuplicateRow, &DeleteRow], cx);
        window.click(cell(1, 2), cx);
        window.render_frame(cx);
        assert_on(window, &[&AddRow, &DuplicateRow, &DeleteRow], cx);
    });
    assert!(menu(cx, "Edit").contains(&"Delete Row ⌘⌫".to_owned()));
    choose(cx, window, &DeleteRow);
    act(cx, window, |window, cx| {
        window.render_frame(cx);
        assert_eq!(label(window, cell(1, 0)), "2, to delete");
    });
    assert!(menu(cx, "Edit").contains(&"Restore Row ⌘⌫".to_owned()));
    choose(cx, window, &AddRow);
    act(cx, window, |window, cx| {
        window.render_frame(cx);
        assert_eq!(label(window, cell(2, 0)), "+1", "under the row picked");
    });
}
