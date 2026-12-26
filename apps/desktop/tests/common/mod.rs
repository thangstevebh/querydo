//! Helpers of the window tests: a store of connections in memory, a headless main window, waiting
//! in real time for the engine, and finding what the window shows.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, ElementId, ScrollDelta, TestAppContext, Window,
    WindowOptions, point, px, size,
};
use qd_core::ConnectionConfig;
use qd_desktop::bridge::EngineBridge;
use qd_desktop::menu_row::InWindow;
use qd_desktop::sidebar::Connections;
use qd_desktop::tree::{Line, NodeKey, Row};
use qd_desktop::window::MainWindow;
use qd_desktop::workspace::Workspaces;
use qd_engine::{Engine, KnownHosts, RunState, Secrets, Settings, TunnelOptions};
use qd_store::{
    AddOptions, ConnectionStore, MemorySecrets, Prompt, SavedConnection, SecretError, SecretStore,
};
use secrecy::SecretString;

/// What the app calls the keychain in its hints: `keyring` on Linux.
pub const KEYCHAIN: &str = if cfg!(target_os = "linux") {
    "keyring"
} else {
    "Keychain"
};

pub mod folders;
#[path = "../../../../crates/qd-driver/src/time_limit.rs"]
pub mod time_limit;

pub fn row(ix: usize) -> ElementId {
    ("connection", ix).into()
}

pub fn empty_dir() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "qd-desktop-window-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An empty file is an empty SQLite database.
pub fn sqlite_file(name: &str) -> PathBuf {
    let path = empty_dir().join(name);
    std::fs::write(&path, b"").unwrap();
    path
}

pub struct Saved {
    pub store: Arc<ConnectionStore>,
    pub secrets: Arc<MemorySecrets>,
}

impl Saved {
    pub fn list(&self) -> Vec<SavedConnection> {
        self.store.list().unwrap().connections
    }
}

pub fn store(names: &[(&str, &str)]) -> Saved {
    let secrets = Arc::new(MemorySecrets::default());
    let store = ConnectionStore::new(empty_dir(), secrets.clone());
    for (name, url) in names {
        let (config, _) = ConnectionConfig::from_url(url).unwrap();
        store
            .add(name, &config, AddOptions::default(), None, Prompt::Never)
            .unwrap();
    }
    Saved {
        store: Arc::new(store),
        secrets,
    }
}

pub fn open(cx: &mut TestAppContext, saved: &Saved) -> AnyWindowHandle {
    start(cx, saved, None);
    open_window(cx)
}

/// Without `workspace`, the window keeps no tabs.
pub fn start(cx: &mut TestAppContext, saved: &Saved, workspace: Option<Workspaces>) {
    start_with(cx, saved, workspace, EngineBridge::new().unwrap());
}

/// SSH host keys come from `known_hosts` only, and trusting one writes there: the user's
/// `~/.ssh/known_hosts` and querydo's own file stay out of the tests.
pub fn open_with_known_hosts(
    cx: &mut TestAppContext,
    saved: &Saved,
    known_hosts: PathBuf,
) -> AnyWindowHandle {
    let bridge = EngineBridge::with_known_hosts(KnownHosts::with_files(None, Some(known_hosts)));
    start_with(cx, saved, None, bridge.unwrap());
    open_window(cx)
}

/// As [`open_with_known_hosts`]; names of SSH servers come from `config`, never from the user's
/// `~/.ssh/config`.
pub fn open_with_ssh_config(
    cx: &mut TestAppContext,
    saved: &Saved,
    known_hosts: PathBuf,
    config: PathBuf,
) -> AnyWindowHandle {
    let options = TunnelOptions {
        config_file: Some(config),
        ..TunnelOptions::default()
    };
    open_with_tunnels(cx, saved, known_hosts, options)
}

/// As [`open_with_known_hosts`], with tunnel options of the test's own: its `~/.ssh/config`, its
/// `ssh`.
pub fn open_with_tunnels(
    cx: &mut TestAppContext,
    saved: &Saved,
    known_hosts: PathBuf,
    options: TunnelOptions,
) -> AnyWindowHandle {
    let known_hosts = KnownHosts::with_files(None, Some(known_hosts));
    let bridge = EngineBridge::with_tunnels(known_hosts, options);
    start_with(cx, saved, None, bridge.unwrap());
    open_window(cx)
}

/// The session's memory limit is `bytes`.
pub fn open_with_memory_cap(
    cx: &mut TestAppContext,
    saved: &Saved,
    bytes: usize,
) -> AnyWindowHandle {
    start_with(
        cx,
        saved,
        None,
        EngineBridge::with_memory_cap(bytes).unwrap(),
    );
    open_window(cx)
}

fn start_with(
    cx: &mut TestAppContext,
    saved: &Saved,
    workspace: Option<Workspaces>,
    bridge: EngineBridge,
) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        qd_desktop::theme::init(cx);
        qd_desktop::bind_keys(cx);
        cx.set_global(bridge);
        cx.set_global(Connections(saved.store.clone()));
        if let Some(workspace) = workspace {
            cx.set_global(workspace);
        }
    });
}

pub fn open_window(cx: &mut TestAppContext) -> AnyWindowHandle {
    let options = WindowOptions {
        window_bounds: Some(gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds {
            origin: Default::default(),
            size: size(px(1200.), px(760.)),
        })),
        ..Default::default()
    };
    cx.update(|cx| {
        gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| MainWindow::new(window, cx))
        })
    })
    .unwrap()
    .0
}

/// Waits in real time: a try of a connection runs on the engine's own threads.
pub async fn settle(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    what: &str,
    mut done: impl FnMut(&mut Window, &mut App) -> bool,
) {
    cx.executor().allow_parking();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let ready = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                done(window, cx)
            })
            .unwrap();
        if ready {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().timer(Duration::from_millis(10)).await;
    }
}

/// Gives work in the background time to finish, for checking that nothing happened.
pub async fn pause(cx: &mut TestAppContext) {
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().timer(Duration::from_millis(10)).await;
    }
}

pub fn shows(window: &Window, id: &'static str) -> bool {
    window.try_find(id).is_some_and(|found| found.visible())
}

pub fn label(window: &Window, id: impl Into<ElementId>) -> String {
    window.find(id).label().unwrap_or_default().to_owned()
}

/// `enter`, the button of `Enter` in `dialog`, has the focus and is right of the `others`.
pub fn opens_on(
    window: &mut Window,
    dialog: &'static str,
    enter: &'static str,
    others: &[&'static str],
) {
    let scoped = window.within(dialog);
    assert_eq!(
        scoped.find(enter).focused(),
        Some(true),
        "{enter} of {dialog} has the focus"
    );
    let right = scoped.find(enter).bounds().origin.x;
    for other in others {
        assert!(
            scoped.find(*other).bounds().origin.x < right,
            "{other} is left of {enter} in {dialog}"
        );
    }
}

/// Whether `dialog` has an icon by its title: only the question before dangerous statements.
pub fn has_title_icon(window: &mut Window, dialog: &'static str) -> bool {
    window.within(dialog).try_find("title-icon").is_some()
}

/// Picks a database in the Type field of the connection dialog: `type-sqlite`.
pub fn pick_type(window: &mut Window, id: &'static str, cx: &mut App) {
    window.click("field-type", cx);
    window.render_frame(cx);
    window.click(id, cx);
    window.render_frame(cx);
}

/// Replaces the text of a field of the connection dialog.
pub fn fill(window: &mut Window, field: &'static str, text: &str, cx: &mut App) {
    window.click(field, cx);
    window.press(&key("cmd-a"), cx);
    window.press("backspace", cx);
    window.input(text, cx);
}

/// One update of the window. Events between views, such as the sidebar asking for a dialog,
/// arrive when the update ends: what they open shows in the next `act`.
pub fn act(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&mut Window, &mut App),
) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window, cx)
    })
    .unwrap();
}

/// One update in the smallest window the app allows, in a usual one and in a tall one, each
/// without the menu row of Linux and with it.
pub fn at_each_size(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    mut f: impl FnMut(&mut Window, &mut App),
) {
    for row in [false, true] {
        for (width, height) in [(720., 420.), (1200., 760.), (1600., 1200.)] {
            cx.update(|cx| cx.set_global(InWindow(row)));
            cx.simulate_window_resize(window, size(px(width), px(height)));
            act(cx, window, &mut f);
        }
    }
    cx.update(|cx| cx.set_global(InWindow(false)));
}

/// `inner` is whole inside `outer`.
pub fn holds(window: &Window, outer: &'static str, inner: impl Into<ElementId>) {
    let inner = inner.into();
    let (around, within) = (
        window.find(outer).bounds(),
        window.find(inner.clone()).bounds(),
    );
    // A box with a line over it scrolls by its whole height, the line too.
    assert!(
        within.top() >= around.top() && within.bottom() <= around.bottom() + px(1.),
        "{inner} is at {}..{}, {outer} at {}..{}, in a window of {:?}",
        within.top(),
        within.bottom(),
        around.top(),
        around.bottom(),
        window.viewport_size()
    );
}

/// The dialog ends inside the window, with its title and `buttons` whole in it.
pub fn fits(window: &Window, dialog: &'static str, buttons: &[&'static str]) {
    let room = window.viewport_size();
    let bottom = window.find(dialog).bounds().bottom();
    assert!(
        bottom <= room.height,
        "{dialog} ends at {bottom} in a window of {room:?}"
    );
    for button in buttons {
        holds(window, dialog, *button);
    }
}

/// The wheel over `id`: up to its start or down to its end.
pub fn wheel(window: &mut Window, id: &'static str, down: bool, cx: &mut App) {
    let by = px(if down { -9000. } else { 9000. });
    window.scroll(id, ScrollDelta::Pixels(point(px(0.), by)), cx);
}

/// The window has room for the dialog as it is drawn, so nothing in it scrolls.
pub fn roomy(window: &Window) -> bool {
    window.viewport_size().height >= px(760.)
}

/// The `middle` of a dialog scrolls from `first` to `last`; with room for both it does not move.
pub fn scrolls(
    window: &mut Window,
    middle: &'static str,
    first: impl Into<ElementId>,
    last: impl Into<ElementId>,
    cx: &mut App,
) {
    let (first, last) = (first.into(), last.into());
    if roomy(window) {
        holds(window, middle, first.clone());
        holds(window, middle, last.clone());
    }
    wheel(window, middle, true, cx);
    holds(window, middle, last);
    wheel(window, middle, false, cx);
    holds(window, middle, first);
}

pub async fn message_starting(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    start: &str,
) -> String {
    let mut text = String::new();
    settle(cx, window, start, |window, _| {
        text = window
            .try_find("dialog-message")
            .and_then(|found| found.label().map(str::to_owned))
            .unwrap_or_default();
        text.starts_with(start)
    })
    .await;
    text
}

pub async fn dialog_closed(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the dialog to close", |window, _| {
        !shows(window, "connection-dialog") && !shows(window, "delete-dialog")
    })
    .await;
}

pub fn postgres_url() -> String {
    std::env::var("QD_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://qd:qd_test@127.0.0.1:55432/qd_test".to_owned())
}

pub fn tab(ix: usize) -> ElementId {
    ("tab", ix).into()
}

pub fn unsaved(ix: usize) -> ElementId {
    ("unsaved", ix).into()
}

/// Places looked at for a tab: the tabs of a group that is not open are not drawn, so the drawn
/// ones need not start at 0.
const TABS_SCANNED: usize = 256;

/// The tabs of the open group, by their labels.
pub fn tabs(window: &Window) -> Vec<String> {
    (0..TABS_SCANNED)
        .filter_map(|ix| window.try_find(tab(ix)))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

/// The place of the tab in front among all tabs, the ones not drawn included.
pub fn active_tab(window: &Window) -> usize {
    (0..TABS_SCANNED)
        .find(|ix| {
            window
                .try_find(tab(*ix))
                .is_some_and(|found| found.selected() == Some(true))
        })
        .expect("an active tab")
}

/// The place among all tabs of the drawn tab named `title`.
pub fn tab_ix(window: &Window, title: &str) -> Option<usize> {
    (0..TABS_SCANNED).find(|ix| {
        window
            .try_find(tab(*ix))
            .is_some_and(|found| found.label() == Some(title))
    })
}

/// Brings the tab named `title` to the front, opening its group first.
pub fn show_tab(window: &mut Window, title: &str, cx: &mut App) {
    for ix in 0.. {
        if let Some(found) = tab_ix(window, title) {
            window.click(tab(found), cx);
            return;
        }
        assert!(window.try_find(group(ix)).is_some(), "no tab {title:?}");
        window.click(group(ix), cx);
        window.render_frame(cx);
    }
}

pub fn group(ix: usize) -> ElementId {
    ("tab-group", ix).into()
}

/// The labels of the groups of tabs, in order.
pub fn groups(window: &Window) -> Vec<String> {
    (0..)
        .map_while(|ix| window.try_find(group(ix)))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

/// The label of the open group.
pub fn open_group(window: &Window) -> String {
    (0..)
        .map_while(|ix| window.try_find(group(ix)))
        .find(|found| found.selected() == Some(true))
        .and_then(|found| found.label().map(str::to_owned))
        .expect("an open group")
}

/// Presses `keys` one after the other, drawing after each as the app would. Keys are written
/// as on macOS; `key` turns them into this system's.
pub fn keys(window: &mut Window, keys: &[&str], cx: &mut App) {
    for one in keys {
        window.press(&key(one), cx);
        window.render_frame(cx);
    }
}

/// A key written as on macOS, as this system types it: `cmd-s` is `ctrl-s` on Linux.
pub fn key(key: &str) -> String {
    qd_desktop::shortcuts::bound(key)
}

/// What a click holds to add one more: ⌘, Ctrl on Linux.
pub fn one_more() -> gpui_kit::Modifiers {
    if cfg!(target_os = "linux") {
        gpui_kit::Modifiers::control()
    } else {
        gpui_kit::Modifiers::command()
    }
}

/// A key that moves in text, written as on macOS: Linux moves to the start or end of a line
/// with `home` and `end`, of the text with `ctrl-home` and `ctrl-end`; its `ctrl-left` goes a
/// word left.
pub fn text_key(key: &'static str) -> &'static str {
    if !cfg!(target_os = "linux") {
        return key;
    }
    match key {
        "cmd-left" => "home",
        "cmd-right" => "end",
        "cmd-up" => "ctrl-home",
        "cmd-down" => "ctrl-end",
        "alt-left" => "ctrl-left",
        "alt-right" => "ctrl-right",
        other => other,
    }
}

/// A key written as on macOS, as this system writes it: `⇧⌘J`, or `Ctrl+Shift+J` on Linux.
pub fn shown_key(key: &str) -> String {
    qd_desktop::shortcuts::label(key)
}

/// The app hears of the edit when the update ends. A key that acts on the text typed, such as
/// `cmd-enter`, goes in the next [`act`], as each key does in the app: in the same one, the menu
/// of suggestions opens after the run.
pub fn type_text(window: &mut Window, text: &str, cx: &mut App) {
    window.input(text, cx);
    window.render_frame(cx);
}

/// Waits for the label of `id` to start with `start`.
pub async fn label_starting(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<ElementId>,
    start: &str,
) -> String {
    cx.executor().allow_parking();
    let id = id.into();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .try_find(id.clone())
                    .and_then(|found| found.label().map(str::to_owned))
                    .unwrap_or_default()
            })
            .unwrap();
        if text.starts_with(start) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {start:?} on {id:?}, it says {text:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().timer(Duration::from_millis(10)).await;
    }
}

/// Answers Run Anyway to the question before a dangerous statement.
pub async fn run_anyway(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the question", |window, _| {
        shows(window, "confirm-dialog")
    })
    .await;
    act(cx, window, |window, cx| window.click("run-anyway", cx));
}

pub async fn run_ended(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the end of the run", |window, _| {
        window.find("run").disabled() != Some(true)
    })
    .await;
}

/// No export under way in the tab shown: its line, under the grid or in the status bar, is gone. On
/// a new connection Run is on during the export, so `run_ended` does not wait for it.
pub async fn export_ended(cx: &mut TestAppContext, window: AnyWindowHandle) {
    settle(cx, window, "the end of the export", |window, _| {
        window.try_find("export-progress").is_none() && window.try_find("status-export").is_none()
    })
    .await;
}

/// Result tabs have the ids of their slots, which grow with each run.
pub fn result_tab_ids(window: &Window) -> Vec<ElementId> {
    (0..1024usize)
        .map(|id| ElementId::from(("result-tab", id)))
        .filter(|id| window.try_find(id.clone()).is_some())
        .collect()
}

pub fn result_tabs(window: &Window) -> Vec<String> {
    result_tab_ids(window)
        .into_iter()
        .map(|id| label(window, id))
        .collect()
}

pub fn result_tab(window: &Window, name: &str) -> ElementId {
    result_tab_ids(window)
        .into_iter()
        .find(|id| label(window, id.clone()) == name)
        .unwrap_or_else(|| panic!("no result tab {name:?} in {:?}", result_tabs(window)))
}

pub fn message_lines(window: &Window) -> Vec<String> {
    (0usize..)
        .map_while(|ix| window.try_find(("message-line", ix)))
        .map(|found| found.label().unwrap_or_default().trim_end().to_owned())
        .collect()
}

/// The last line of Messages, once it starts with `start`: a script's summary.
pub async fn summary_starting(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    start: &str,
) -> String {
    let mut line = String::new();
    settle(cx, window, start, |window, _| {
        line = message_lines(window).pop().unwrap_or_default();
        line.starts_with(start)
    })
    .await;
    line
}

/// The last line of Messages.
pub fn summary(window: &Window) -> String {
    message_lines(window).pop().unwrap_or_default()
}

pub fn message_line(window: &Window, start: &str) -> usize {
    let lines = message_lines(window);
    lines
        .iter()
        .rposition(|line| line.starts_with(start))
        .unwrap_or_else(|| panic!("no line starting with {start:?} in {lines:?}"))
}

/// The table names the cells of its fixed column, the row numbers, apart from the others.
pub fn cell(row: usize, col: usize) -> ElementId {
    let name = match col {
        0 => format!("table-cell:{row}:{col}"),
        _ => format!("table-cell-{row}:{col}"),
    };
    ElementId::Name(name.into())
}

pub fn main_window(window: &Window, cx: &App) -> gpui_kit::Entity<MainWindow> {
    gpui_kit::base::Root::read(window, cx)
        .view()
        .clone()
        .downcast::<MainWindow>()
        .expect("the main window")
}

/// The text selected in the editor of the active tab.
pub fn selected_text(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    cx.update_window(window, |_, window, cx| {
        let main = main_window(window, cx);
        let editor = main
            .read(cx)
            .active_editor(cx)
            .expect("the tab has an editor")
            .read(cx);
        editor.value()[editor.selected_range()].to_owned()
    })
    .unwrap()
}

pub fn clipboard(cx: &mut TestAppContext) -> String {
    cx.read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default()
}

pub fn mysql_url() -> String {
    std::env::var("QD_TEST_MYSQL_URL")
        .unwrap_or_else(|_| "mysql://qd:qd_test@127.0.0.1:53306/qd_test".to_owned())
}

/// Runs `sql` statement by statement, outside the app.
pub fn build(url: &str, sql: &str) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let engine = Engine::with_default_drivers(Settings::default());
        let (config, password) = ConnectionConfig::from_url(url).unwrap();
        let session = engine
            .open(
                &config,
                &Secrets::database(password),
                engine.session_options(),
            )
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "cannot connect to build the tables: {error}; start the databases with \
                     `docker compose -f docker/compose.yml up -d --wait`"
                )
            });
        for statement in qd_sql::split(sql, config.kind.sql().unwrap()) {
            let text = statement.text(sql);
            let mut run = session.run(text).await.unwrap();
            run.load_all();
            let status = run.finished().await;
            assert_eq!(status.state, RunState::Done, "{text}: {status:?}");
        }
        let _ = session.close().await;
    });
}

pub fn editor_text(window: &Window, cx: &App) -> String {
    main_window(window, cx)
        .read(cx)
        .active_editor(cx)
        .expect("the tab has an editor")
        .read(cx)
        .value()
        .to_string()
}

/// Counts reads of the keychain.
#[derive(Default)]
pub struct Counting {
    secrets: MemorySecrets,
    pub reads: AtomicUsize,
}

impl SecretStore for Counting {
    fn get(&self, account: &str, prompt: Prompt) -> Result<Option<SecretString>, SecretError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.secrets.get(account, prompt)
    }

    fn set(&self, account: &str, secret: &SecretString, prompt: Prompt) -> Result<(), SecretError> {
        self.secrets.set(account, secret, prompt)
    }

    fn delete(&self, account: &str, prompt: Prompt) -> Result<(), SecretError> {
        self.secrets.delete(account, prompt)
    }
}

/// One connection whose password is in a keychain that counts its reads.
pub fn saved_with_password(name: &str, url: &str) -> (Saved, Arc<Counting>, SavedConnection) {
    let (config, password) = ConnectionConfig::from_url(url).unwrap();
    let counting = Arc::new(Counting::default());
    let store = ConnectionStore::new(empty_dir(), counting.clone());
    store
        .add(
            name,
            &config,
            AddOptions::default(),
            password.as_ref(),
            Prompt::Never,
        )
        .unwrap();
    let saved = store.list().unwrap().connections.remove(0);
    counting.reads.store(0, Ordering::SeqCst);
    (
        Saved {
            store: Arc::new(store),
            secrets: Arc::new(MemorySecrets::default()),
        },
        counting,
        saved,
    )
}

pub fn suggestion(ix: usize) -> ElementId {
    ("suggest-row", ix).into()
}

pub fn suggestions(window: &Window) -> Vec<String> {
    (0..)
        .map_while(|ix| window.try_find(suggestion(ix)))
        .map(|found| found.label().unwrap_or_default().to_owned())
        .collect()
}

/// Waits for the menu to list `first` first, and gives the whole list.
pub async fn suggests(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    first: &str,
) -> Vec<String> {
    let mut shown = Vec::new();
    settle(cx, window, first, |window, _| {
        shown = suggestions(window);
        shown.first().is_some_and(|label| label == first)
    })
    .await;
    shown
}

pub fn tree_rows(window: &Window, cx: &App) -> Vec<Row> {
    main_window(window, cx)
        .read(cx)
        .sidebar()
        .read(cx)
        .rows()
        .to_vec()
}

pub fn named(row: &Row, name: &str) -> bool {
    matches!(&row.line, Line::Node { name: shown, .. } if &**shown == name)
}

/// The place of the row at `path`: each name is looked for under the row of the name before it.
pub fn find(window: &Window, cx: &App, path: &[&str]) -> Option<usize> {
    let rows = tree_rows(window, cx);
    let mut range = 0..rows.len();
    let mut found = None;
    for name in path {
        let ix = range.clone().find(|&ix| named(&rows[ix], name))?;
        let end = (ix + 1..rows.len())
            .find(|&below| rows[below].depth <= rows[ix].depth)
            .unwrap_or(rows.len());
        range = ix + 1..end;
        found = Some(ix);
    }
    found
}

pub fn place(window: &Window, cx: &App, path: &[&str]) -> usize {
    find(window, cx, path).unwrap_or_else(|| panic!("no row {path:?}"))
}

pub fn is_open(window: &Window, cx: &App, path: &[&str]) -> bool {
    find(window, cx, path).is_some_and(|ix| {
        matches!(
            tree_rows(window, cx)[ix].line,
            Line::Node {
                open: Some(true),
                ..
            }
        )
    })
}

/// The element of the row at `ix`, scrolled whole into the sidebar first.
pub fn reveal(window: &mut Window, ix: usize, cx: &mut App) -> ElementId {
    let rows = tree_rows(window, cx);
    // A connection's row is named by its place among the connections, in a folder or not.
    let id: ElementId = match &rows[ix].key {
        NodeKey::Connection(id) if rows[ix].is_node() => row(main_window(window, cx)
            .read(cx)
            .sidebar()
            .read(cx)
            .connections()
            .and_then(|mut all| all.position(|saved| saved.id == *id))
            .expect("a listed connection")),
        _ => ("tree-row", ix).into(),
    };
    for _ in 0..200 {
        let list = window.find("connections").bounds();
        let shown = window.try_find(id.clone()).map(|found| found.bounds());
        let above =
            || (0..rows.len()).find(|&other| window.try_find(("tree-row", other)).is_some());
        let step = match shown {
            Some(shown) if shown.top() < list.top() => 60.,
            Some(shown) if shown.bottom() > list.bottom() => -60.,
            Some(_) => return id,
            None if above().is_some_and(|first| first > ix) => 60.,
            None => -60.,
        };
        window.scroll(
            "connections",
            ScrollDelta::Pixels(point(px(0.), px(step))),
            cx,
        );
        window.render_frame(cx);
    }
    panic!("row {ix} never shows whole");
}

pub fn open_node(window: &mut Window, path: &[&str], cx: &mut App) {
    let ix = place(window, cx, path);
    reveal(window, ix, cx);
    window.click(("tree-toggle", ix), cx);
    window.render_frame(cx);
}

pub async fn tree_shows(cx: &mut TestAppContext, window: AnyWindowHandle, path: &[&str]) {
    settle(cx, window, &format!("{path:?}"), |window, cx| {
        find(window, cx, path).is_some()
    })
    .await;
}

/// Data of `table` under `connection` and `namespace`, by a double-click in the tree.
pub async fn open_data(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    connection: &str,
    namespace: &str,
    table: &str,
) {
    tree_shows(cx, window, &[connection]).await;
    let open = cx
        .update_window(window, |_, window, cx| is_open(window, cx, &[connection]))
        .unwrap();
    if !open {
        act(cx, window, |window, cx| {
            open_node(window, &[connection], cx)
        });
    }
    tree_shows(cx, window, &[connection, namespace]).await;
    let open = cx
        .update_window(window, |_, window, cx| {
            is_open(window, cx, &[connection, namespace])
        })
        .unwrap();
    if !open {
        act(cx, window, |window, cx| {
            open_node(window, &[connection, namespace], cx)
        });
    }
    tree_shows(cx, window, &[connection, namespace, "Tables"]).await;
    let open = cx
        .update_window(window, |_, window, cx| {
            is_open(window, cx, &[connection, namespace, "Tables"])
        })
        .unwrap();
    if !open {
        act(cx, window, |window, cx| {
            open_node(window, &[connection, namespace, "Tables"], cx)
        });
    }
    tree_shows(cx, window, &[connection, namespace, table]).await;
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &[connection, namespace, table]);
        let id = reveal(window, ix, cx);
        window.double_click(id, cx);
    });
    run_ended(cx, window).await;
}
