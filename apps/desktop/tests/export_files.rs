//! The files of one export: the Files row of the Export Result dialog, what the files are called,
//! the question before files are replaced that the save panel did not ask about, and what Messages
//! says of several files. SQLite files in the temp directory.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, ElementId, TestAppContext, Window};
use qd_core::ConnectionConfig;
use qd_desktop::workspace::Workspaces;
use qd_store::{AddOptions, Prompt};

#[allow(dead_code)]
mod common;

use common::*;

const BIG: &str = "create table big(id integer primary key, note text);
     with recursive n(i) as (select 1 union all select i + 1 from n where i < 2500)
     insert into big select i, 'n' || i from n;";

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    act(cx, window, move |window, cx| window.click(id, cx));
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    act(cx, window, |window, cx| keys(window, &[key], cx));
}

fn check<T>(cx: &mut TestAppContext, window: AnyWindowHandle, f: impl FnOnce(&Window) -> T) -> T {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        f(window)
    })
    .unwrap()
}

async fn asks(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| shows(window, id)).await;
}

async fn closed(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    settle(cx, window, id, |window, _| !shows(window, id)).await;
}

/// The data of `big`, 2,500 rows, in front, on a window that keeps its workspace in `keep`.
async fn big(cx: &mut TestAppContext, keep: Option<&Path>) -> AnyWindowHandle {
    let url = format!("sqlite://{}", sqlite_file("shop.sqlite").display());
    build(&url, BIG);
    let saved = store(&[]);
    let (config, _) = ConnectionConfig::from_url(&url).unwrap();
    saved
        .store
        .add("shop", &config, AddOptions::default(), None, Prompt::Never)
        .unwrap();
    start(
        cx,
        &saved,
        keep.map(|dir| Workspaces::open(Some(dir.to_owned()))),
    );
    let window = open_window(cx);
    settle(cx, window, "the row", |window, _| {
        window.try_find(row(0)).is_some()
    })
    .await;
    act(cx, window, |window, cx| window.double_click(row(0), cx));
    run(cx, window).await;
    window
}

async fn run(cx: &mut TestAppContext, window: AnyWindowHandle) {
    click(cx, window, "editor-area");
    act(cx, window, |window, cx| {
        keys(window, &["cmd-a"], cx);
        type_text(window, "select * from big order by id", cx);
    });
    act(cx, window, |window, cx| keys(window, &["cmd-enter"], cx));
    run_ended(cx, window).await;
}

async fn open_dialog(cx: &mut TestAppContext, window: AnyWindowHandle) {
    press(cx, window, "cmd-shift-e");
    asks(cx, window, "export-dialog").await;
}

/// `Enter` in the dialog, then the save panel answers `path`.
async fn choose(cx: &mut TestAppContext, window: AnyWindowHandle, path: &Path) {
    press(cx, window, "enter");
    closed(cx, window, "export-dialog").await;
    assert!(cx.did_prompt_for_new_path(), "the save panel opens");
    let path = path.to_owned();
    cx.simulate_new_path_selection(|_| Some(path));
}

async fn ended(cx: &mut TestAppContext, window: AnyWindowHandle, start: &str) -> String {
    let text = label_starting(cx, window, "messages-notice", start).await;
    export_ended(cx, window).await;
    text
}

fn to_result(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| {
        let id = result_tab_ids(window).pop().expect("a result tab");
        window.click(id, cx);
    });
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn gunzip(path: &Path) -> String {
    let file =
        std::fs::File::open(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut text = String::new();
    flate2::read::MultiGzDecoder::new(file)
        .read_to_string(&mut text)
        .unwrap();
    text
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn split_every(cx: &mut TestAppContext, window: AnyWindowHandle, rows: &str) {
    act(cx, window, |window, cx| {
        fill(window, "export-split-rows", rows, cx)
    });
}

/// Neither box on, no line; then what each writes. The number counts only while the file splits,
/// and its problem is said under it.
#[gpui_kit::test]
async fn the_files_row_names_what_it_writes(cx: &mut TestAppContext) {
    let window = big(cx, None).await;
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert!(!shows(window, "export-files-hint"));
        assert_eq!(window.find("export-split-rows").value(), Some("1,000,000"));
    });
    split_every(cx, window, "5000");
    check(cx, window, |window| {
        assert_eq!(
            window.find("export-split-rows").value(),
            Some("1,000,000"),
            "off until the box is on"
        );
    });
    click(cx, window, "export-gzip");
    check(cx, window, |window| {
        assert_eq!(label(window, "export-files-hint"), "Writes big.csv.gz.");
    });
    click(cx, window, "format-jsonl");
    check(cx, window, |window| {
        assert_eq!(label(window, "export-files-hint"), "Writes big.jsonl.gz.");
    });
    click(cx, window, "export-split");
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-files-hint"),
            "Writes big-001.jsonl.gz, big-002.jsonl.gz, … next to the name you choose."
        );
    });
    click(cx, window, "format-csv");
    click(cx, window, "export-gzip");
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-files-hint"),
            "Writes big-001.csv, big-002.csv, … next to the name you choose."
        );
    });

    split_every(cx, window, "999");
    check(cx, window, |window| {
        assert_eq!(
            label(window, "export-split-problem"),
            "Use a number of rows from 1,000 to 1,000,000,000."
        );
        assert!(!shows(window, "export-files-hint"));
        assert_eq!(window.find("export-confirm").disabled(), Some(true));
    });
    press(cx, window, "enter");
    assert!(!cx.did_prompt_for_new_path(), "Enter does nothing");
    click(cx, window, "export-split");
    check(cx, window, |window| {
        assert!(!shows(window, "export-split-problem"));
        assert_ne!(window.find("export-confirm").disabled(), Some(true));
    });
}

/// Split and compressed: each file has its header, Messages counts them and names the first and
/// the last, and the numbered files of an earlier export are named and left as they were.
#[gpui_kit::test]
async fn a_split_export_counts_its_files_and_names_those_left(cx: &mut TestAppContext) {
    let keep = empty_dir().join("workspace");
    let window = big(cx, Some(&keep)).await;
    let out = empty_dir();
    for number in [2, 4, 5] {
        std::fs::write(out.join(format!("big-00{number}.csv.gz")), "old").unwrap();
    }
    open_dialog(cx, window).await;
    click(cx, window, "export-gzip");
    click(cx, window, "export-split");
    split_every(cx, window, "1,000");
    choose(cx, window, &out.join("big.csv.gz")).await;
    asks(cx, window, "replace-dialog").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "replace-explanation"),
            "big-002.csv.gz, big-004.csv.gz and big-005.csv.gz are in that folder already. The \
             export replaces the files whose numbers it uses and leaves the others."
        );
    });
    click(cx, window, "confirm-replace");
    let text = ended(cx, window, "Exported ").await;
    assert!(
        text.starts_with("Exported 2,500 rows (")
            && text.contains(") to 3 files, big-001.csv.gz to big-003.csv.gz, in "),
        "{text}"
    );
    check(cx, window, |window| {
        assert_eq!(
            label(window, "messages-also"),
            "big-004.csv.gz and big-005.csv.gz in that folder are from an earlier export. \
             querydo left them as they are."
        );
        assert!(shows(window, "show-in-finder"));
    });
    assert_eq!(
        entries(&out),
        [
            "big-001.csv.gz",
            "big-002.csv.gz",
            "big-003.csv.gz",
            "big-004.csv.gz",
            "big-005.csv.gz"
        ]
    );
    for (number, first, rows) in [(1, 1, 1_000), (2, 1_001, 1_000), (3, 2_001, 500)] {
        let text = gunzip(&out.join(format!("big-00{number}.csv.gz")));
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("id,note"));
        assert_eq!(lines.next(), Some(&*format!("{first},n{first}")));
        assert_eq!(text.lines().count(), rows + 1, "file {number}");
    }
    assert_eq!(read(&out.join("big-004.csv.gz")), "old");

    // The next dialog has the same boxes and number, as the format.
    to_result(cx, window);
    open_dialog(cx, window).await;
    check(cx, window, |window| {
        assert_eq!(window.find("export-split-rows").value(), Some("1,000"));
        assert_eq!(
            label(window, "export-files-hint"),
            "Writes big-001.csv.gz, big-002.csv.gz, … next to the name you choose."
        );
    });
    press(cx, window, "escape");
    let kept: serde_json::Value =
        serde_json::from_str(&read(&keep.join("workspace.json"))).unwrap();
    assert_eq!(kept["export"]["gzip"], true);
    assert_eq!(kept["export"]["split_rows"], 1_000);
}

/// A split that fits in one file still numbers it, and says one file.
#[gpui_kit::test]
async fn a_split_of_few_rows_writes_one_numbered_file(cx: &mut TestAppContext) {
    let window = big(cx, None).await;
    let out = empty_dir();
    open_dialog(cx, window).await;
    click(cx, window, "export-split");
    split_every(cx, window, "2500");
    choose(cx, window, &out.join("big.csv")).await;
    let text = ended(cx, window, "Exported ").await;
    assert!(text.contains(" to big-001.csv in "), "{text}");
    check(cx, window, |window| {
        assert!(!shows(window, "messages-also"));
        assert!(!shows(window, "replace-dialog"), "nothing was there");
    });
    assert_eq!(entries(&out), ["big-001.csv"]);
}

/// macOS asks about the name left in its panel. The app asks about the one it adds `.gz` to,
/// and not a second time about the same name.
#[gpui_kit::test]
async fn the_app_asks_only_about_names_macos_did_not(cx: &mut TestAppContext) {
    let window = big(cx, None).await;
    let out = empty_dir();
    let there = out.join("big.csv.gz");
    std::fs::write(&there, "old").unwrap();

    open_dialog(cx, window).await;
    click(cx, window, "export-gzip");
    choose(cx, window, &out.join("big.csv")).await;
    asks(cx, window, "replace-dialog").await;
    check(cx, window, |window| {
        assert_eq!(
            label(window, "replace-explanation"),
            "big.csv.gz is in that folder already. The export replaces it."
        );
    });
    // Enter is Cancel: nothing is written.
    press(cx, window, "enter");
    closed(cx, window, "replace-dialog").await;
    assert_eq!(read(&there), "old");
    assert_eq!(entries(&out), ["big.csv.gz"]);

    open_dialog(cx, window).await;
    choose(cx, window, &there).await;
    let text = ended(cx, window, "Exported ").await;
    assert!(text.contains(" to big.csv.gz in "), "{text}");
    assert_eq!(gunzip(&there).lines().count(), 2_501);
}

/// A split that cannot be written says no file was, as the name chosen is no file's.
#[gpui_kit::test]
async fn a_split_that_fails_names_no_file(cx: &mut TestAppContext) {
    let window = big(cx, None).await;
    let gone: PathBuf = empty_dir().join("gone");
    open_dialog(cx, window).await;
    click(cx, window, "export-split");
    choose(cx, window, &gone.join("big.csv")).await;
    let text = ended(cx, window, "Export failed").await;
    assert!(text.ends_with(". No file was written."), "{text}");
}
