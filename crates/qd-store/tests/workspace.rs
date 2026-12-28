//! The workspace folder of the desktop app.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{PoisonError, RwLock};
use std::time::{Duration, UNIX_EPOCH};

use qd_core::{CollectionName, RelationKind};
use qd_store::{
    ChartView, CollectionOrder, CollectionPage, CollectionTab, ConnectionId, CopyTarget,
    DocumentSort, DocumentsPage, DocumentsTab, DotSize, ExportChoices, ExportFormat, FileStamp,
    FolderId, GraphLabel, Layout, PropertiesPart, ResultsState, StoreError, Tab, TabId, TabKind,
    TablePage, Workspace, WorkspaceIndex, data_dir,
};
use serde::{Deserialize, Serialize};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("qd-workspace-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir.join("workspace")
}

/// Starting a child process copies every file this process has open into the child until the
/// child's program starts, the locks of other tests among them: a test that lets go of a lock
/// and takes it again would find it still held. Children start on the write side, and every
/// open of a store takes the read side.
static CHILDREN: RwLock<()> = RwLock::new(());

fn spawn(command: &mut Command) -> Child {
    let _turn = CHILDREN.write().unwrap_or_else(PoisonError::into_inner);
    command.spawn().unwrap()
}

fn open_workspace(dir: impl Into<PathBuf>) -> Result<(Workspace, WorkspaceIndex), StoreError> {
    let _turn = CHILDREN.read().unwrap_or_else(PoisonError::into_inner);
    Workspace::open(dir)
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn sample() -> WorkspaceIndex {
    let mut draft = Tab::new(
        "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10".parse().unwrap(),
        TabKind::Draft {
            title: "Query 1".to_owned(),
        },
    );
    draft.connection = Some("0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42".parse().unwrap());
    draft.cursor = 120;
    let mut file = Tab::new(
        "a9170b6c-3f2d-4e8a-8b1c-7d5e6f4a3b21".parse().unwrap(),
        TabKind::File {
            path: PathBuf::from("/Users/me/report.sql"),
            unsaved: true,
            seen: Some(FileStamp {
                modified: UNIX_EPOCH + Duration::new(1_764_066_660, 123_456_789),
                len: 1834,
            }),
        },
    );
    file.connection = Some("7c40e2d8-1a2b-4c3d-9e8f-0a1b2c3d4e5f".parse().unwrap());
    let mut index = WorkspaceIndex::default();
    index.active = Some(draft.id);
    index.tabs = vec![draft, file];
    index
}

const SAMPLE_JSON: &str = r#"{
  "version": 1,
  "active": "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10",
  "tabs": [
    {
      "id": "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10",
      "kind": "draft",
      "title": "Query 1",
      "connection": "0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42",
      "cursor": 120
    },
    {
      "id": "a9170b6c-3f2d-4e8a-8b1c-7d5e6f4a3b21",
      "kind": "file",
      "path": "/Users/me/report.sql",
      "connection": "7c40e2d8-1a2b-4c3d-9e8f-0a1b2c3d4e5f",
      "cursor": 0,
      "unsaved": true,
      "file": {
        "modified_ns": 1764066660123456789,
        "len": 1834
      }
    }
  ]
}
"#;

#[test]
fn a_new_workspace_is_empty_and_private() {
    let dir = temp_dir("new");
    let (workspace, index) = open_workspace(&dir).unwrap();
    assert_eq!(index, WorkspaceIndex::default());
    assert_eq!(workspace.dir(), dir);
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&dir.join("tabs")), 0o700);
    assert_eq!(mode(&dir.join("workspace.lock")), 0o600);
    assert!(
        !dir.join("workspace.json").exists(),
        "opening writes no index"
    );
}

#[test]
fn the_index_is_saved_and_read_back() {
    let dir = temp_dir("index");
    let (workspace, _) = open_workspace(&dir).unwrap();
    workspace.save_index(&sample()).unwrap();
    let path = dir.join("workspace.json");
    assert_eq!(fs::read_to_string(&path).unwrap(), SAMPLE_JSON);
    assert_eq!(mode(&path), 0o600);
    drop(workspace);

    let (_, index) = open_workspace(&dir).unwrap();
    assert_eq!(index, sample());
}

#[test]
fn unknown_keys_survive_a_save() {
    let dir = temp_dir("unknown");
    fs::create_dir_all(&dir).unwrap();
    let text = r#"{
  "version": 1,
  "window": { "width": 1400 },
  "tabs": [
    { "id": "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10", "kind": "draft", "title": "Query 1",
      "scroll": 42 }
  ]
}"#;
    fs::write(dir.join("workspace.json"), text).unwrap();
    let (workspace, mut index) = open_workspace(&dir).unwrap();
    index.tabs[0].cursor = 7;
    workspace.save_index(&index).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
    assert_eq!(saved["window"]["width"], 1400);
    assert_eq!(saved["tabs"][0]["scroll"], 42);
    assert_eq!(saved["tabs"][0]["cursor"], 7);
}

#[test]
fn export_choices_are_saved_and_read_back() {
    let dir = temp_dir("export");
    let (workspace, mut index) = open_workspace(&dir).unwrap();
    assert_eq!(index.export, None);
    workspace.save_index(&index).unwrap();
    let saved = fs::read_to_string(dir.join("workspace.json")).unwrap();
    assert!(!saved.contains("export"), "no choices yet, no key: {saved}");

    index.export = Some(ExportChoices {
        format: ExportFormat::JsonLines,
        delimiter: ';',
        header: false,
        csv_null: "NULL".to_owned(),
        tsv_null: String::new(),
        bom: true,
        insert_one_row: true,
        gzip: true,
        split: true,
        split_rows: 250_000,
    });
    workspace.save_index(&index).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
    assert_eq!(
        saved["export"],
        serde_json::json!({
            "format": "jsonl", "delimiter": ";", "header": false, "csv_null": "NULL",
            "tsv_null": "", "bom": true, "insert_one_row": true, "gzip": true, "split": true,
            "split_rows": 250_000,
        })
    );
    drop(workspace);
    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.export, index.export);
}

#[test]
fn export_choices_missing_keys_take_qd_defaults() {
    assert_eq!(
        ExportChoices::default(),
        ExportChoices {
            format: ExportFormat::Csv,
            delimiter: ',',
            header: true,
            csv_null: String::new(),
            tsv_null: "\\N".to_owned(),
            bom: false,
            insert_one_row: false,
            gzip: false,
            split: false,
            split_rows: 1_000_000,
        }
    );
    for (format, expected) in [
        ("csv", ExportFormat::Csv),
        ("tsv", ExportFormat::Tsv),
        ("json", ExportFormat::Json),
        ("jsonl", ExportFormat::JsonLines),
        ("insert", ExportFormat::Insert),
    ] {
        let dir = temp_dir(&format!("export-{format}"));
        fs::create_dir_all(&dir).unwrap();
        let text = format!(r#"{{"version": 1, "export": {{"format": "{format}", "bom": true}}}}"#);
        fs::write(dir.join("workspace.json"), text).unwrap();
        let (_, index) = open_workspace(&dir).unwrap();
        assert_eq!(
            index.export,
            Some(ExportChoices {
                format: expected,
                bom: true,
                ..ExportChoices::default()
            })
        );
    }
}

#[test]
fn unreadable_export_choices_are_dropped_and_the_tabs_kept() {
    for (i, export) in [
        r#""csv""#,
        r#"{"format": "xlsx"}"#,
        r#"{"delimiter": ";;"}"#,
        r#"{"header": "yes"}"#,
        "null",
    ]
    .into_iter()
    .enumerate()
    {
        let dir = temp_dir(&format!("export-bad-{i}"));
        fs::create_dir_all(&dir).unwrap();
        let text = format!(
            r#"{{"version": 1, "export": {export}, "tabs": [
  {{"id": "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10", "kind": "draft", "title": "Query 1"}}
]}}"#
        );
        fs::write(dir.join("workspace.json"), text).unwrap();
        let (workspace, index) = open_workspace(&dir).unwrap();
        assert_eq!(index.export, None, "{export}");
        assert_eq!(index.tabs.len(), 1, "{export}");
        workspace.save_index(&index).unwrap();
        let saved = fs::read_to_string(dir.join("workspace.json")).unwrap();
        assert!(!saved.contains("export"), "{export}: {saved}");
    }
}

#[test]
fn the_layout_is_saved_and_read_back() {
    let dir = temp_dir("layout");
    let (workspace, mut index) = open_workspace(&dir).unwrap();
    assert_eq!(index.layout, None);
    workspace.save_index(&index).unwrap();
    let saved = fs::read_to_string(dir.join("workspace.json")).unwrap();
    assert!(
        !saved.contains("layout"),
        "nothing moved yet, no key: {saved}"
    );

    for (results, word) in [
        (ResultsState::Normal, "normal"),
        (ResultsState::Hidden, "hidden"),
        (ResultsState::Maximized, "maximized"),
    ] {
        let mut layout = Layout::default();
        layout.editor_height = Some(331.5);
        layout.results = Some(results);
        layout.sidebar_width = Some(312.);
        index.layout = Some(layout);
        workspace.save_index(&index).unwrap();
        let saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
        assert_eq!(
            saved["layout"],
            serde_json::json!({"editor_height": 331.5, "results": word, "sidebar_width": 312.0})
        );
        let read: WorkspaceIndex = serde_json::from_value(saved).unwrap();
        assert_eq!(read.layout, index.layout, "{word}");
    }

    let mut layout = Layout::default();
    layout.sidebar_width = Some(200.);
    index.layout = Some(layout);
    workspace.save_index(&index).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
    assert_eq!(saved["layout"], serde_json::json!({"sidebar_width": 200.0}));
    drop(workspace);
    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.layout, index.layout);
}

/// The folders open in the tree: no key while none is open; an entry that is not a folder's id is
/// dropped alone, and a value that is not a list is no folder open.
#[test]
fn the_open_folders_are_saved_and_read_back() {
    let dir = temp_dir("open-folders");
    let (workspace, mut index) = open_workspace(&dir).unwrap();
    assert!(index.open_folders.is_empty());
    workspace.save_index(&index).unwrap();
    let saved = fs::read_to_string(dir.join("workspace.json")).unwrap();
    assert!(
        !saved.contains("open_folders"),
        "none open, no key: {saved}"
    );

    let (a, b) = (FolderId::new(), FolderId::new());
    index.open_folders = vec![a, b];
    workspace.save_index(&index).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
    assert_eq!(
        saved["open_folders"],
        serde_json::json!([a.to_string(), b.to_string()])
    );
    drop(workspace);
    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.open_folders, vec![a, b]);

    for (json, expected) in [
        (
            format!(r#"{{"version": 1, "open_folders": ["{a}", "not an id", 7, "{b}"]}}"#),
            vec![a, b],
        ),
        (
            r#"{"version": 1, "open_folders": "all"}"#.to_owned(),
            Vec::new(),
        ),
        (
            r#"{"version": 1, "open_folders": null}"#.to_owned(),
            Vec::new(),
        ),
    ] {
        let read: WorkspaceIndex = serde_json::from_str(&json).unwrap();
        assert_eq!(read.open_folders, expected, "{json}");
    }
}

/// The folder of Export Tables for each connection: no key before the first export; an entry that
/// cannot be read is dropped alone.
#[test]
fn the_export_folders_are_saved_and_read_back() {
    let dir = temp_dir("export-folders");
    let (workspace, mut index) = open_workspace(&dir).unwrap();
    assert!(index.export_folders.is_empty());
    workspace.save_index(&index).unwrap();
    let saved = fs::read_to_string(dir.join("workspace.json")).unwrap();
    assert!(
        !saved.contains("export_folders"),
        "none yet, no key: {saved}"
    );

    let (a, b) = (ConnectionId::new(), ConnectionId::new());
    index.export_folders =
        BTreeMap::from([(a, PathBuf::from("/tmp/a b")), (b, PathBuf::from("/tmp/ñ"))]);
    workspace.save_index(&index).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
    assert_eq!(saved["export_folders"][a.to_string()], "/tmp/a b");
    drop(workspace);
    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.export_folders, index.export_folders);

    for (json, expected) in [
        (
            format!(
                r#"{{"version": 1, "export_folders": {{"{a}": "/tmp/a", "not an id": "/x", "{b}": 7}}}}"#
            ),
            BTreeMap::from([(a, PathBuf::from("/tmp/a"))]),
        ),
        (
            r#"{"version": 1, "export_folders": ["/tmp/a"]}"#.to_owned(),
            BTreeMap::new(),
        ),
        (
            r#"{"version": 1, "export_folders": null}"#.to_owned(),
            BTreeMap::new(),
        ),
    ] {
        let read: WorkspaceIndex = serde_json::from_str(&json).unwrap();
        assert_eq!(read.export_folders, expected, "{json}");
    }
}

/// The target of Copy Tables for each source connection: no key before the first copy; an entry
/// that cannot be read is dropped alone.
#[test]
fn the_copy_targets_are_saved_and_read_back() {
    let dir = temp_dir("copy-targets");
    let (workspace, mut index) = open_workspace(&dir).unwrap();
    assert!(index.copy.is_empty());
    workspace.save_index(&index).unwrap();
    let saved = fs::read_to_string(dir.join("workspace.json")).unwrap();
    assert!(!saved.contains("\"copy\""), "none yet, no key: {saved}");

    let (a, b, c) = (
        ConnectionId::new(),
        ConnectionId::new(),
        ConnectionId::new(),
    );
    let target = |connection, namespace: &str| CopyTarget {
        connection,
        namespace: namespace.to_owned(),
    };
    index.copy = BTreeMap::from([(a, target(b, "public")), (c, target(c, "ñ \"x\""))]);
    workspace.save_index(&index).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
    assert_eq!(saved["copy"][a.to_string()]["connection"], b.to_string());
    assert_eq!(saved["copy"][a.to_string()]["namespace"], "public");
    drop(workspace);
    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.copy, index.copy);

    for (json, expected) in [
        (
            format!(
                r#"{{"version": 1, "copy": {{
                    "{a}": {{"connection": "{b}", "namespace": "public", "later": 1}},
                    "not an id": {{"connection": "{b}", "namespace": "x"}},
                    "{b}": {{"connection": "{a}"}},
                    "{c}": {{"connection": "not an id", "namespace": "x"}}
                }}}}"#
            ),
            BTreeMap::from([(a, target(b, "public"))]),
        ),
        (r#"{"version": 1, "copy": [1]}"#.to_owned(), BTreeMap::new()),
        (
            r#"{"version": 1, "copy": null}"#.to_owned(),
            BTreeMap::new(),
        ),
    ] {
        let read: WorkspaceIndex = serde_json::from_str(&json).unwrap();
        assert_eq!(read.copy, expected, "{json}");
    }
}

/// A deleted connection leaves nothing behind: its export folder, the target it copied into, and
/// every copy that went into it.
#[test]
fn a_deleted_connection_is_forgotten() {
    let (a, b, c) = (
        ConnectionId::new(),
        ConnectionId::new(),
        ConnectionId::new(),
    );
    let target = |connection, namespace: &str| CopyTarget {
        connection,
        namespace: namespace.to_owned(),
    };
    let mut index = WorkspaceIndex::default();
    index.export_folders = BTreeMap::from([(a, PathBuf::from("/a")), (b, PathBuf::from("/b"))]);
    index.copy = BTreeMap::from([
        (a, target(b, "public")),
        (b, target(c, "public")),
        (c, target(b, "dst")),
    ]);
    assert!(index.forget(b));
    assert_eq!(
        index.export_folders,
        BTreeMap::from([(a, PathBuf::from("/a"))])
    );
    assert_eq!(index.copy, BTreeMap::new());
    assert!(!index.forget(b), "nothing left to forget");

    index.copy = BTreeMap::from([(a, target(a, "other"))]);
    assert!(index.forget(a));
    assert!(index.copy.is_empty());
    index.copy = BTreeMap::from([(a, target(b, "public"))]);
    assert!(!index.forget(c));
    assert_eq!(index.copy.len(), 1);
}

/// Each value of `layout` is read on its own: one the app cannot read is `None`, and the others
/// stay.
#[test]
fn an_unreadable_layout_value_is_dropped_alone() {
    for (i, (layout, height, results, width)) in [
        (
            r#"{"editor_height": "tall", "results": "hidden", "sidebar_width": 300}"#,
            None,
            Some(ResultsState::Hidden),
            Some(300.),
        ),
        (
            r#"{"editor_height": 200, "results": "sideways", "sidebar_width": 300}"#,
            Some(200.),
            None,
            Some(300.),
        ),
        (
            r#"{"editor_height": 200, "results": "maximized", "sidebar_width": [300]}"#,
            Some(200.),
            Some(ResultsState::Maximized),
            None,
        ),
        (
            r#"{"editor_height": null, "results": 1, "sidebar_width": true}"#,
            None,
            None,
            None,
        ),
        (r#"{"results": "Hidden"}"#, None, None, None),
        ("{}", None, None, None),
    ]
    .into_iter()
    .enumerate()
    {
        let dir = temp_dir(&format!("layout-value-{i}"));
        fs::create_dir_all(&dir).unwrap();
        let text = format!(r#"{{"version": 1, "layout": {layout}}}"#);
        fs::write(dir.join("workspace.json"), text).unwrap();
        let (_, index) = open_workspace(&dir).unwrap();
        let read = index.layout.expect(layout);
        assert_eq!(read.editor_height, height, "{layout}");
        assert_eq!(read.results, results, "{layout}");
        assert_eq!(read.sidebar_width, width, "{layout}");
    }
}

/// The value panel's state rides in `layout` beside the rest, each value read on its own.
#[test]
fn the_value_panel_is_kept_in_the_layout() {
    let dir = temp_dir("layout-value-panel");
    let (workspace, mut index) = open_workspace(&dir).unwrap();
    for (open, width) in [(true, 412.5), (false, 240.)] {
        let mut layout = Layout::default();
        layout.results = Some(ResultsState::Normal);
        layout.value_panel = Some(open);
        layout.value_panel_width = Some(width);
        index.layout = Some(layout);
        workspace.save_index(&index).unwrap();
        let saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
        assert_eq!(
            saved["layout"],
            serde_json::json!({"results": "normal", "value_panel": open, "value_panel_width": width})
        );
        let read: WorkspaceIndex = serde_json::from_value(saved).unwrap();
        assert_eq!(read.layout, index.layout, "{open}");
    }

    for (i, (layout, open, width, height)) in [
        (
            r#"{"value_panel": "yes", "value_panel_width": 380, "editor_height": 200}"#,
            None,
            Some(380.),
            Some(200.),
        ),
        (
            r#"{"value_panel": true, "value_panel_width": "wide", "editor_height": 200}"#,
            Some(true),
            None,
            Some(200.),
        ),
        (
            r#"{"value_panel": 1, "value_panel_width": null, "editor_height": "tall", "pipeline_height": []}"#,
            None,
            None,
            None,
        ),
        (r#"{"editor_height": 200}"#, None, None, Some(200.)),
    ]
    .into_iter()
    .enumerate()
    {
        let dir = temp_dir(&format!("layout-value-panel-{i}"));
        fs::create_dir_all(&dir).unwrap();
        let text = format!(r#"{{"version": 1, "layout": {layout}}}"#);
        fs::write(dir.join("workspace.json"), text).unwrap();
        let (_, index) = open_workspace(&dir).unwrap();
        let read = index.layout.expect(layout);
        assert_eq!(read.value_panel, open, "{layout}");
        assert_eq!(read.value_panel_width, width, "{layout}");
        assert_eq!(read.editor_height, height, "{layout}");
    }
}

#[test]
fn an_unreadable_layout_is_dropped_and_the_tabs_kept() {
    for (i, layout) in [r#""normal""#, "268", "[268, 248]", "null"]
        .into_iter()
        .enumerate()
    {
        let dir = temp_dir(&format!("layout-bad-{i}"));
        fs::create_dir_all(&dir).unwrap();
        let text = format!(
            r#"{{"version": 1, "layout": {layout}, "tabs": [
  {{"id": "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10", "kind": "draft", "title": "Query 1"}}
]}}"#
        );
        fs::write(dir.join("workspace.json"), text).unwrap();
        let (workspace, index) = open_workspace(&dir).unwrap();
        assert_eq!(index.layout, None, "{layout}");
        assert_eq!(index.tabs.len(), 1, "{layout}");
        workspace.save_index(&index).unwrap();
        let saved = fs::read_to_string(dir.join("workspace.json")).unwrap();
        assert!(!saved.contains("layout"), "{layout}: {saved}");
    }
}

/// A later version may add to `layout`; this one keeps what it does not know.
#[test]
fn unknown_layout_keys_are_kept() {
    let dir = temp_dir("layout-unknown");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("workspace.json"),
        r#"{"version": 1, "layout": {"editor_height": 300, "history_width": 520}}"#,
    )
    .unwrap();
    let (workspace, mut index) = open_workspace(&dir).unwrap();
    let mut layout = index.layout.clone().unwrap();
    assert_eq!(layout.editor_height, Some(300.));
    layout.editor_height = Some(120.);
    layout.results = Some(ResultsState::Hidden);
    index.layout = Some(layout);
    workspace.save_index(&index).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
    assert_eq!(
        saved["layout"],
        serde_json::json!({"editor_height": 120.0, "results": "hidden", "history_width": 520})
    );
}

fn table_tab(page: TablePage, part: PropertiesPart) -> Tab {
    let mut tab = Tab::new(
        "3e1d9c2b-7a64-4f05-8c3e-6b2a1d0f9e87".parse().unwrap(),
        TabKind::Table {
            namespace: "public".to_owned(),
            relation: "orders".to_owned(),
            relation_kind: RelationKind::Table,
            page,
            part,
            filter: String::new(),
            order: String::new(),
        },
    );
    tab.connection = Some("0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42".parse().unwrap());
    tab
}

/// A table tab keeps its table and what it shows; it has no text file.
#[test]
fn a_table_tab_is_saved_and_read_back() {
    let dir = temp_dir("table-tab");
    let (workspace, _) = open_workspace(&dir).unwrap();
    let mut index = sample();
    let table = table_tab(TablePage::Properties, PropertiesPart::ForeignKeys);
    index.tabs.push(table.clone());
    index.active = Some(table.id);
    workspace.save_index(&index).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
    assert_eq!(
        saved["tabs"][2],
        serde_json::json!({
            "id": "3e1d9c2b-7a64-4f05-8c3e-6b2a1d0f9e87",
            "kind": "table",
            "connection": "0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42",
            "cursor": 0,
            "namespace": "public",
            "relation": "orders",
            "relation_kind": "table",
            "page": "properties",
            "part": "foreign_keys"
        })
    );
    assert_eq!(workspace.read_tab(table.id).unwrap(), None);
    drop(workspace);

    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read, index);
}

/// A query tab points at a query of the query store; its name and text are there.
#[test]
fn a_query_tab_is_saved_and_read_back() {
    let dir = temp_dir("query-tab");
    let (workspace, _) = open_workspace(&dir).unwrap();
    let mut index = sample();
    let mut tab = Tab::new(
        "3e1d9c2b-7a64-4f05-8c3e-6b2a1d0f9e87".parse().unwrap(),
        TabKind::Query {
            query: "9b8a7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d".parse().unwrap(),
        },
    );
    tab.connection = Some("0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42".parse().unwrap());
    tab.cursor = 42;
    index.tabs.push(tab.clone());
    workspace.save_index(&index).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
    assert_eq!(
        saved["tabs"][2],
        serde_json::json!({
            "id": "3e1d9c2b-7a64-4f05-8c3e-6b2a1d0f9e87",
            "kind": "query",
            "query": "9b8a7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d",
            "connection": "0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42",
            "cursor": 42
        })
    );
    drop(workspace);

    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read, index);
}

/// Every page, part and kind of relation keeps its name in `workspace.json`.
#[test]
fn every_table_tab_value_round_trips() {
    let pages = [
        (TablePage::Data, "data"),
        (TablePage::Properties, "properties"),
        (TablePage::Visual, "visual"),
    ];
    let parts = [
        (PropertiesPart::Columns, "columns"),
        (PropertiesPart::Constraints, "constraints"),
        (PropertiesPart::ForeignKeys, "foreign_keys"),
        (PropertiesPart::References, "references"),
        (PropertiesPart::Indexes, "indexes"),
        (PropertiesPart::Triggers, "triggers"),
        (PropertiesPart::Ddl, "ddl"),
    ];
    let kinds = [
        (RelationKind::Table, "table"),
        (RelationKind::View, "view"),
        (RelationKind::MaterializedView, "materialized_view"),
        (RelationKind::ForeignTable, "foreign_table"),
    ];
    for (page, page_name) in pages {
        for (part, part_name) in parts {
            for (kind, kind_name) in kinds {
                let mut tab = table_tab(page, part);
                if let TabKind::Table { relation_kind, .. } = &mut tab.kind {
                    *relation_kind = kind;
                }
                let json = serde_json::to_value(&tab).unwrap();
                assert_eq!(
                    (&json["page"], &json["part"], &json["relation_kind"]),
                    (
                        &serde_json::json!(page_name),
                        &serde_json::json!(part_name),
                        &serde_json::json!(kind_name)
                    )
                );
                assert_eq!(serde_json::from_value::<Tab>(json).unwrap(), tab);
            }
        }
    }
}

/// A page, part or kind this version cannot read, or none at all, takes its default rather than
/// failing the workspace: a newer app may add a part. Keys it does not know are kept.
#[test]
fn a_table_tab_reads_leniently() {
    let dir = temp_dir("table-lenient");
    fs::create_dir_all(&dir).unwrap();
    let text = r#"{
  "version": 1,
  "tabs": [
    { "id": "3e1d9c2b-7a64-4f05-8c3e-6b2a1d0f9e87", "kind": "table",
      "namespace": "sales", "relation": "orders" },
    { "id": "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10", "kind": "table",
      "namespace": "sales", "relation": "order_totals", "relation_kind": "sequence",
      "page": "diagram", "part": "partitions", "where": "total > 0" },
    { "id": "a9170b6c-3f2d-4e8a-8b1c-7d5e6f4a3b21", "kind": "table",
      "namespace": "", "relation": "t", "relation_kind": 3, "page": null, "part": ["ddl"] }
  ]
}"#;
    fs::write(dir.join("workspace.json"), text).unwrap();
    let (workspace, index) = open_workspace(&dir).unwrap();
    let tables: Vec<_> = index
        .tabs
        .iter()
        .map(|tab| match &tab.kind {
            TabKind::Table {
                namespace,
                relation,
                relation_kind,
                page,
                part,
                ..
            } => (
                namespace.as_str(),
                relation.as_str(),
                *relation_kind,
                *page,
                *part,
            ),
            other => panic!("{other:?}"),
        })
        .collect();
    let defaults = (
        RelationKind::Table,
        TablePage::Data,
        PropertiesPart::Columns,
    );
    assert_eq!(
        tables,
        [
            ("sales", "orders", defaults.0, defaults.1, defaults.2),
            ("sales", "order_totals", defaults.0, defaults.1, defaults.2),
            ("", "t", defaults.0, defaults.1, defaults.2),
        ]
    );
    assert_eq!(index.tabs[0].connection, None);
    workspace.save_index(&index).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
    assert_eq!(saved["tabs"][1]["where"], "total > 0");
    assert_eq!(saved["tabs"][1]["part"], "columns");
}

/// The WHERE and ORDER BY fields of Data are kept as typed, newlines, quotes and comments included;
/// blank fields write no key.
#[test]
fn a_table_tab_keeps_its_where_and_order_by() {
    let dir = temp_dir("table-filter");
    let (workspace, mut index) = open_workspace(&dir).unwrap();
    let mut typed = table_tab(TablePage::Data, PropertiesPart::Columns);
    if let TabKind::Table { filter, order, .. } = &mut typed.kind {
        *filter = "status = 'paid'\n  and note like '%\"Ω\"%' -- this week".to_owned();
        *order = "placed_at desc, \"Total\"".to_owned();
    }
    let mut blank = table_tab(TablePage::Properties, PropertiesPart::Indexes);
    blank.id = TabId::new();
    index.tabs = vec![typed.clone(), blank.clone()];
    workspace.save_index(&index).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("workspace.json")).unwrap()).unwrap();
    assert_eq!(
        (&saved["tabs"][0]["filter"], &saved["tabs"][0]["order"]),
        (
            &serde_json::json!("status = 'paid'\n  and note like '%\"Ω\"%' -- this week"),
            &serde_json::json!("placed_at desc, \"Total\"")
        )
    );
    let keys: Vec<_> = saved["tabs"][1]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert!(!keys.contains(&"filter".to_owned()), "{keys:?}");
    assert!(!keys.contains(&"order".to_owned()), "{keys:?}");
    drop(workspace);

    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.tabs, [typed, blank]);
}

/// A WHERE or ORDER BY that is not text is blank, and the tab is kept.
#[test]
fn a_table_tab_with_fields_it_cannot_read_keeps_them_blank() {
    let dir = temp_dir("table-filter-bad");
    fs::create_dir_all(&dir).unwrap();
    let text = r#"{
  "version": 1,
  "tabs": [
    { "id": "3e1d9c2b-7a64-4f05-8c3e-6b2a1d0f9e87", "kind": "table",
      "namespace": "sales", "relation": "orders", "filter": 5, "order": ["total"] },
    { "id": "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10", "kind": "table",
      "namespace": "sales", "relation": "items", "filter": null, "order": "" }
  ]
}"#;
    fs::write(dir.join("workspace.json"), text).unwrap();
    let (_, index) = open_workspace(&dir).unwrap();
    let fields: Vec<_> = index
        .tabs
        .iter()
        .map(|tab| match &tab.kind {
            TabKind::Table {
                relation,
                filter,
                order,
                ..
            } => (relation.as_str(), filter.as_str(), order.as_str()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(fields, [("orders", "", ""), ("items", "", "")]);
}

fn collection_tab(id: &str, collection: &str, place: usize) -> CollectionTab {
    let mut tab = CollectionTab::new(
        id.parse().unwrap(),
        "7c40e2d8-1a2b-4c3d-9e8f-0a1b2c3d4e5f".parse().unwrap(),
        collection.to_owned(),
    );
    tab.place = place;
    tab
}

const PRODUCTS: &str = "0f7c6a35-6d0a-4f5b-8e53-1c9d2b7a4e60";
const IMAGES: &str = "c2b8a7d4-94f1-4f0e-a1d6-5e3f0b9c8d71";

#[test]
fn the_tabs_of_collections_are_saved_and_read_back() {
    let dir = temp_dir("collections");
    let (workspace, _) = open_workspace(&dir).unwrap();
    let mut index = sample();
    index.collections = vec![
        collection_tab(PRODUCTS, "products", 0),
        collection_tab(IMAGES, "obrázek \"nový\"", 3),
    ];
    index.active = Some(PRODUCTS.parse().unwrap());
    workspace.save_index(&index).unwrap();
    let text = fs::read_to_string(dir.join("workspace.json")).unwrap();
    assert!(
        text.contains(
            r#"  "collections": [
    {
      "id": "0f7c6a35-6d0a-4f5b-8e53-1c9d2b7a4e60",
      "connection": "7c40e2d8-1a2b-4c3d-9e8f-0a1b2c3d4e5f",
      "collection": "products",
      "place": 0
    },"#
        ),
        "{text}"
    );
    drop(workspace);

    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read, index);
}

#[test]
fn the_tabs_of_documents_have_a_key_of_their_own() {
    let dir = temp_dir("documents");
    let (workspace, _) = open_workspace(&dir).unwrap();
    let mut index = sample();
    let connection = "7c40e2d8-1a2b-4c3d-9e8f-0a1b2c3d4e5f".parse().unwrap();
    let name = CollectionName::new("shop", "orders.2026");
    let mut tab = DocumentsTab::new(PRODUCTS.parse().unwrap(), connection, name.clone());
    tab.place = 2;
    index.documents = vec![tab.clone()];
    index.collections = vec![collection_tab(IMAGES, "images", 0)];
    workspace.save_index(&index).unwrap();
    let path = dir.join("workspace.json");
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        text.contains(
            r#"  "documents": [
    {
      "id": "0f7c6a35-6d0a-4f5b-8e53-1c9d2b7a4e60",
      "connection": "7c40e2d8-1a2b-4c3d-9e8f-0a1b2c3d4e5f",
      "database": "shop",
      "collection": "orders.2026",
      "place": 2
    }
  ]"#
        ),
        "{text}"
    );
    drop(workspace);

    // An entry that cannot be read goes alone, and what a later version adds to one stays.
    let changed = text
        .replace(r#""documents": ["#, r#""documents": [{"id": 7}, "#)
        .replace(r#""place": 2"#, r#""place": 2, "later": "kept""#);
    fs::write(&path, changed).unwrap();
    let (workspace, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.documents.len(), 1);
    assert_eq!(read.documents[0].name(), name);
    assert_eq!(
        (&read.collections, &read.tabs),
        (&index.collections, &index.tabs)
    );
    workspace.save_index(&read).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains(r#""later": "kept""#), "{text}");

    // The filter as it was typed; one that is no text is none.
    let mut index = read;
    index.documents[0].filter = "{status: 'paid'} // the paid\n".into();
    workspace.save_index(&index).unwrap();
    drop(workspace);
    let (workspace, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.documents, index.documents);
    drop(workspace);
    let text = fs::read_to_string(&path).unwrap();
    let written = r#""filter": "{status: 'paid'} // the paid\n""#;
    assert!(text.contains(written), "{text}");
    fs::write(&path, text.replace(written, r#""filter": 7"#)).unwrap();
    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.documents[0].filter, "");
    assert_eq!(read.documents[0].name(), name);
}

#[test]
fn a_tab_of_documents_keeps_its_sort_and_the_columns_added() {
    let dir = temp_dir("documents-sort");
    let (workspace, _) = open_workspace(&dir).unwrap();
    let mut index = sample();
    let connection = "7c40e2d8-1a2b-4c3d-9e8f-0a1b2c3d4e5f".parse().unwrap();
    let name = CollectionName::new("shop", "orders");
    let mut tab = DocumentsTab::new(PRODUCTS.parse().unwrap(), connection, name);
    let key = |path: &[&str]| path.iter().map(|name| (*name).to_owned()).collect();
    let by = |path: &[&str], descending| DocumentSort {
        key: key(path),
        descending,
    };
    tab.order = vec![by(&["placed_at"], true), by(&["address", "city"], false)];
    tab.columns = vec![key(&["address", "city"]), key(&["a.b", "c"])];
    index.documents = vec![tab];
    workspace.save_index(&index).unwrap();
    drop(workspace);
    let path = dir.join("workspace.json");
    let text = fs::read_to_string(&path).unwrap();
    let on_one_line: String = text.split_whitespace().collect();
    let order = r#""order":[{"key":["placed_at"],"descending":true},{"key":["address","city"]}]"#;
    let columns = r#""columns":[["address","city"],["a.b","c"]]"#;
    assert!(on_one_line.contains(order), "{text}");
    assert!(on_one_line.contains(columns), "{text}");
    let (workspace, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.documents, index.documents);
    drop(workspace);

    // What cannot be read goes alone.
    let changed = on_one_line
        .replace(r#"{"key":["placed_at"],"descending":true}"#, r#"{"key":7}"#)
        .replace(r#"["a.b","c"]"#, r#""a.b""#);
    fs::write(&path, changed).unwrap();
    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.documents[0].order, [by(&["address", "city"], false)]);
    assert_eq!(read.documents[0].columns, [key(&["address", "city"])]);
}

#[test]
fn a_tab_of_documents_keeps_its_pipeline_and_the_part_in_front() {
    let dir = temp_dir("documents-pipeline");
    let (workspace, _) = open_workspace(&dir).unwrap();
    let mut index = sample();
    let connection = "7c40e2d8-1a2b-4c3d-9e8f-0a1b2c3d4e5f".parse().unwrap();
    let name = CollectionName::new("shop", "orders");
    let mut tab = DocumentsTab::new(PRODUCTS.parse().unwrap(), connection, name);
    tab.page = DocumentsPage::Pipeline;
    tab.pipeline = "[\n  {$match: {a: 'Köln'}}, // only these\n  {$gro\n]".into();
    index.documents = vec![tab];
    workspace.save_index(&index).unwrap();
    drop(workspace);
    let path = dir.join("workspace.json");
    let text = fs::read_to_string(&path).unwrap();
    let page = r#""page": "pipeline""#;
    let written = r#""pipeline": "[\n  {$match: {a: 'Köln'}}, // only these\n  {$gro\n]""#;
    assert!(text.contains(page) && text.contains(written), "{text}");
    let (workspace, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.documents, index.documents);
    drop(workspace);

    let properties = text.replace(page, r#""page": "properties""#);
    fs::write(&path, &properties).unwrap();
    let (workspace, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.documents[0].page, DocumentsPage::Properties);
    workspace.save_index(&read).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), properties);
    drop(workspace);

    // What cannot be read goes alone.
    let changed = text
        .replace(page, r#""page": "map""#)
        .replace(written, r#""pipeline": [1]"#);
    fs::write(&path, changed).unwrap();
    let (_, read) = open_workspace(&dir).unwrap();
    let read = &read.documents[0];
    assert_eq!((read.page, &*read.pipeline), (DocumentsPage::Data, ""));
    assert_eq!(read.id, index.documents[0].id);
}

#[test]
fn a_tab_of_documents_keeps_that_its_collection_is_gone() {
    let dir = temp_dir("documents-gone");
    let (workspace, _) = open_workspace(&dir).unwrap();
    let mut index = sample();
    let connection = "7c40e2d8-1a2b-4c3d-9e8f-0a1b2c3d4e5f".parse().unwrap();
    let name = CollectionName::new("shop", "orders");
    let there = DocumentsTab::new(PRODUCTS.parse().unwrap(), connection, name);
    index.documents = vec![there.clone()];
    workspace.save_index(&index).unwrap();
    let path = dir.join("workspace.json");
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains("gone"), "{text}");

    index.documents[0].gone = true;
    workspace.save_index(&index).unwrap();
    drop(workspace);
    let text = fs::read_to_string(&path).unwrap();
    let written = r#""gone": true"#;
    assert!(text.contains(written), "{text}");
    let (workspace, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.documents, index.documents);
    drop(workspace);

    fs::write(&path, text.replace(written, r#""gone": "yes""#)).unwrap();
    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read.documents, [there]);
}

#[test]
fn a_collection_tab_keeps_its_filter_and_its_sort() {
    let dir = temp_dir("collections-filter");
    let (workspace, _) = open_workspace(&dir).unwrap();
    let mut index = sample();
    let mut form = collection_tab(PRODUCTS, "products", 0);
    form.filter = r#"{"must":[{"key":"country","match":{"value":"VN"}}]}"#.into();
    form.order = Some(CollectionOrder {
        key: "price".into(),
        descending: true,
    });
    let mut typed = collection_tab(IMAGES, "images", 1);
    typed.filter = r#"{"must": [{"key": "a" "#.into();
    typed.json = true;
    typed.order = Some(CollectionOrder {
        key: "rank".into(),
        descending: false,
    });
    index.collections = vec![form, typed];
    workspace.save_index(&index).unwrap();
    let text = fs::read_to_string(dir.join("workspace.json")).unwrap();
    assert!(
        text.contains(
            r#"      "filter": "{\"must\":[{\"key\":\"country\",\"match\":{\"value\":\"VN\"}}]}",
      "order": {
        "key": "price",
        "descending": true
      }"#
        ),
        "{text}"
    );
    assert!(
        text.contains(
            r#"      "json": true,
      "order": {
        "key": "rank"
      }"#
        ),
        "JSON that does not read yet is kept as typed: {text}"
    );
    drop(workspace);
    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read, index);

    let plain = collection_tab(PRODUCTS, "products", 0);
    let text = serde_json::to_string(&plain).unwrap();
    for key in ["filter", "json", "order"] {
        assert!(!text.contains(key), "no {key} without one: {text}");
    }
}

#[test]
fn a_collection_tab_keeps_its_page_and_the_choices_of_visualize() {
    let dir = temp_dir("collections-visualize");
    let (workspace, _) = open_workspace(&dir).unwrap();
    let mut index = sample();
    let mut map = collection_tab(PRODUCTS, "products", 0);
    map.page = CollectionPage::Visualize;
    map.visualize.points = 5_000;
    map.visualize.vector = Some("obrázek".into());
    map.visualize.color_by = Some("topic".into());
    let mut points_only = collection_tab(IMAGES, "images", 1);
    points_only.page = CollectionPage::Properties;
    points_only.visualize.points = 500;
    index.collections = vec![map, points_only];
    workspace.save_index(&index).unwrap();
    let text = fs::read_to_string(dir.join("workspace.json")).unwrap();
    assert!(
        text.contains(
            r#"      "page": "visualize",
      "visualize": {
        "points": 5000,
        "vector": "obrázek",
        "color_by": "topic"
      }"#
        ),
        "{text}"
    );
    assert!(
        text.contains(
            r#"      "page": "properties",
      "visualize": {
        "points": 500
      }"#
        ),
        "{text}"
    );
    drop(workspace);
    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read, index);

    let plain = collection_tab(PRODUCTS, "products", 0);
    let text = serde_json::to_string(&plain).unwrap();
    for key in ["page", "visualize"] {
        assert!(
            !text.contains(key),
            "no {key} when it is the default: {text}"
        );
    }
}

/// View and the choices of the graph come back; defaults are not written.
#[test]
fn a_collection_tab_keeps_the_view_and_the_choices_of_the_graph() {
    let dir = temp_dir("collections-graph");
    let (workspace, _) = open_workspace(&dir).unwrap();
    let mut index = sample();
    let mut graph = collection_tab(PRODUCTS, "products", 0);
    graph.page = CollectionPage::Visualize;
    graph.visualize.view = ChartView::Graph;
    graph.visualize.graph.points = 500;
    graph.visualize.graph.links = 10;
    graph.visualize.graph.tree = true;
    graph.visualize.graph.dot_size = DotSize::Same;
    graph.visualize.graph.label = GraphLabel::Key("name".into());
    let mut no_labels = collection_tab(IMAGES, "images", 1);
    no_labels.visualize.view = ChartView::Graph;
    no_labels.visualize.graph.label = GraphLabel::None;
    index.collections = vec![graph, no_labels];
    workspace.save_index(&index).unwrap();
    let text = fs::read_to_string(dir.join("workspace.json")).unwrap();
    assert!(
        text.contains(
            r#"      "visualize": {
        "points": 1000,
        "view": "graph",
        "graph": {
          "points": 500,
          "links": 10,
          "tree": true,
          "dot_size": "same",
          "label": {
            "key": "name"
          }
        }
      }"#
        ),
        "{text}"
    );
    assert!(
        text.contains(
            r#"        "view": "graph",
        "graph": {
          "points": 300,
          "links": 5,
          "label": "none"
        }"#
        ),
        "{text}"
    );
    drop(workspace);
    let (_, read) = open_workspace(&dir).unwrap();
    assert_eq!(read, index);

    let mut map_only = collection_tab(PRODUCTS, "products", 0);
    map_only.visualize.points = 500;
    let text = serde_json::to_string(&map_only).unwrap();
    for key in ["view", "graph"] {
        assert!(
            !text.contains(key),
            "no {key} when it is the default: {text}"
        );
    }
}

/// A view or a choice of the graph this version cannot read takes its default, and a choice of a
/// later version is kept.
#[test]
fn a_view_or_a_choice_of_the_graph_it_cannot_read_takes_its_default() {
    let dir = temp_dir("collections-graph-lenient");
    fs::create_dir_all(&dir).unwrap();
    let connection = "7c40e2d8-1a2b-4c3d-9e8f-0a1b2c3d4e5f";
    fs::write(
        dir.join("workspace.json"),
        format!(
            r#"{{"version": 1, "tabs": [], "collections": [
                {{"id": "{PRODUCTS}", "connection": "{connection}", "collection": "products",
                  "visualize": {{"view": "tree", "graph": {{"points": "few", "links": -3,
                    "tree": "yes", "dot_size": "huge", "label": {{"color": 1}},
                    "bends": true}}}}}},
                {{"id": "{IMAGES}", "connection": "{connection}", "collection": "images",
                  "visualize": {{"view": "graph", "graph": 7}}}}
            ]}}"#
        ),
    )
    .unwrap();
    let (workspace, index) = open_workspace(&dir).unwrap();
    let read: Vec<_> = index
        .collections
        .iter()
        .map(|tab| {
            let graph = &tab.visualize.graph;
            (
                tab.visualize.view,
                graph.points,
                graph.links,
                graph.tree,
                graph.dot_size,
                graph.label.clone(),
            )
        })
        .collect();
    let default = (300, 5, false, DotSize::LinksIn, GraphLabel::Id);
    assert_eq!(
        read,
        [
            (
                ChartView::Map,
                default.0,
                default.1,
                default.2,
                default.3,
                default.4.clone()
            ),
            (
                ChartView::Graph,
                default.0,
                default.1,
                default.2,
                default.3,
                default.4
            ),
        ]
    );
    workspace.save_index(&index).unwrap();
    let text = fs::read_to_string(dir.join("workspace.json")).unwrap();
    assert!(
        text.contains(r#""bends": true"#),
        "a choice of a later version is kept: {text}"
    );
}

#[test]
fn a_page_or_a_choice_it_cannot_read_takes_its_default() {
    let dir = temp_dir("collections-visualize-lenient");
    fs::create_dir_all(&dir).unwrap();
    let connection = "7c40e2d8-1a2b-4c3d-9e8f-0a1b2c3d4e5f";
    fs::write(
        dir.join("workspace.json"),
        format!(
            r#"{{"version": 1, "tabs": [], "collections": [
                {{"id": "{PRODUCTS}", "connection": "{connection}", "collection": "products",
                  "page": "of a later version",
                  "visualize": {{"points": "many", "vector": 3, "color_by": "topic",
                                 "lines": true}}}},
                {{"id": "{IMAGES}", "connection": "{connection}", "collection": "images",
                  "page": 2, "visualize": "all"}},
                {{"id": "7c40e2d8-0000-4c3d-9e8f-0a1b2c3d4e5f", "connection": "{connection}",
                  "collection": "notes", "visualize": {{"points": -500}}}}
            ]}}"#
        ),
    )
    .unwrap();
    let (workspace, index) = open_workspace(&dir).unwrap();
    let read: Vec<_> = index
        .collections
        .iter()
        .map(|tab| {
            let map = &tab.visualize;
            let choices = (map.points, map.vector.as_deref(), map.color_by.as_deref());
            (tab.collection.as_str(), tab.page, choices)
        })
        .collect();
    assert_eq!(
        read,
        [
            (
                "products",
                CollectionPage::Data,
                (1_000, None, Some("topic"))
            ),
            ("images", CollectionPage::Data, (1_000, None, None)),
            ("notes", CollectionPage::Data, (1_000, None, None)),
        ]
    );
    workspace.save_index(&index).unwrap();
    let text = fs::read_to_string(dir.join("workspace.json")).unwrap();
    assert!(
        text.contains(r#""lines": true"#),
        "a choice of a later version is kept: {text}"
    );
}

#[test]
fn a_filter_or_sort_it_cannot_read_leaves_the_tab() {
    let dir = temp_dir("collections-filter-lenient");
    fs::create_dir_all(&dir).unwrap();
    let connection = "7c40e2d8-1a2b-4c3d-9e8f-0a1b2c3d4e5f";
    fs::write(
        dir.join("workspace.json"),
        format!(
            r#"{{"version": 1, "tabs": [], "collections": [
                {{"id": "{PRODUCTS}", "connection": "{connection}", "collection": "products",
                  "filter": {{"must": []}}, "json": "yes", "order": "price"}},
                {{"id": "{IMAGES}", "connection": "{connection}", "collection": "images",
                  "order": {{"descending": true}}}}
            ]}}"#
        ),
    )
    .unwrap();
    let (_, index) = open_workspace(&dir).unwrap();
    let read: Vec<_> = index
        .collections
        .iter()
        .map(|tab| {
            (
                tab.collection.as_str(),
                tab.filter.as_str(),
                tab.json,
                tab.order.clone(),
            )
        })
        .collect();
    assert_eq!(
        read,
        [("products", "", false, None), ("images", "", false, None)]
    );
}

#[test]
fn a_collection_tab_it_cannot_read_is_dropped_alone() {
    let dir = temp_dir("collections-lenient");
    fs::create_dir_all(&dir).unwrap();
    let connection = "7c40e2d8-1a2b-4c3d-9e8f-0a1b2c3d4e5f";
    fs::write(
        dir.join("workspace.json"),
        format!(
            r#"{{"version": 1, "tabs": [], "collections": [
                {{"id": "{PRODUCTS}", "connection": "{connection}", "collection": "products",
                  "place": "first", "part": "indexes"}},
                {{"id": "{IMAGES}", "connection": "{connection}"}},
                {{"id": "7", "connection": "{connection}", "collection": "images"}},
                "images",
                {{"id": "{IMAGES}", "connection": "{connection}", "collection": "images"}}
            ]}}"#
        ),
    )
    .unwrap();
    let (workspace, index) = open_workspace(&dir).unwrap();
    let read: Vec<_> = index
        .collections
        .iter()
        .map(|tab| (tab.collection.as_str(), tab.place))
        .collect();
    assert_eq!(
        read,
        [("products", usize::MAX), ("images", 0)],
        "a place it cannot read is after the others"
    );
    workspace.save_index(&index).unwrap();
    let text = fs::read_to_string(dir.join("workspace.json")).unwrap();
    assert!(text.contains(r#""part": "indexes""#), "{text}");

    for other in [r#"{"products": 1}"#, "null", "7"] {
        let dir = temp_dir("collections-shape");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("workspace.json"),
            format!(r#"{{"version": 1, "tabs": [], "collections": {other}}}"#),
        )
        .unwrap();
        let (_, index) = open_workspace(&dir).unwrap();
        assert_eq!(index.collections, [], "{other}");
    }
}

/// `workspace.json` as a querydo from before the tabs of collections reads it: a kind of tab it
/// does not know refuses the file, a key it does not know is written back.
#[derive(Serialize, Deserialize)]
struct Before {
    version: i64,
    active: Option<TabId>,
    tabs: Vec<TabBefore>,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Serialize, Deserialize)]
struct TabBefore {
    id: TabId,
    kind: KindBefore,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum KindBefore {
    Draft,
    Query,
    File,
    Table,
}

#[test]
fn the_version_before_reads_a_workspace_with_collections_and_keeps_them() {
    let dir = temp_dir("collections-before");
    let (workspace, _) = open_workspace(&dir).unwrap();
    let mut index = sample();
    index
        .tabs
        .push(table_tab(TablePage::Data, PropertiesPart::Columns));
    index.collections = vec![collection_tab(PRODUCTS, "products", 1)];
    index.active = Some(PRODUCTS.parse().unwrap());
    workspace.save_index(&index).unwrap();
    drop(workspace);

    let path = dir.join("workspace.json");
    let mut before: Before = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(before.tabs.len(), 3);
    before.tabs.truncate(1);
    before.active = Some(before.tabs[0].id);
    fs::write(&path, serde_json::to_string_pretty(&before).unwrap()).unwrap();

    let (_, after) = open_workspace(&dir).unwrap();
    assert_eq!(after.collections, index.collections);
    assert_eq!(after.tabs, index.tabs[..1]);
}

#[test]
fn tab_files() {
    let dir = temp_dir("tabs");
    let (workspace, _) = open_workspace(&dir).unwrap();
    let id = TabId::new();
    assert_eq!(workspace.read_tab(id).unwrap(), None);
    let text = "select 'Ω' as n;\r\n-- no newline at the end";
    workspace.save_tab(id, text).unwrap();
    let path = workspace.tab_path(id);
    assert_eq!(path, dir.join("tabs").join(format!("{id}.sql")));
    assert_eq!(mode(&path), 0o600);
    assert_eq!(workspace.read_tab(id).unwrap().as_deref(), Some(text));
    workspace.save_tab(id, "").unwrap();
    assert_eq!(workspace.read_tab(id).unwrap().as_deref(), Some(""));
    workspace.remove_tab(id).unwrap();
    assert_eq!(workspace.read_tab(id).unwrap(), None);
    workspace.remove_tab(id).unwrap();

    fs::write(&path, b"select '\xff'").unwrap();
    let error = workspace.read_tab(id).unwrap_err();
    assert!(matches!(error, StoreError::Io { .. }), "{error}");

    let mut left: Vec<String> = fs::read_dir(dir.join("tabs"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, [format!("{id}.sql")], "no temporary file is left");
}

#[test]
fn a_second_open_in_this_process_is_refused() {
    let dir = temp_dir("lock");
    let (first, _) = open_workspace(&dir).unwrap();
    let error = open_workspace(&dir).unwrap_err();
    assert!(
        matches!(error, StoreError::WorkspaceInUse { .. }),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .ends_with("is in use by another running querydo"),
        "{error}"
    );
    drop(first);
    open_workspace(&dir).unwrap();
}

const CHILD_DIR: &str = "QD_WORKSPACE_TEST_CHILD_DIR";

/// Run by `another_app_is_refused` in a child process; does nothing alone. Holds the workspace
/// until its stdin closes.
#[test]
fn child_holds_the_workspace() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let (_workspace, _) = open_workspace(PathBuf::from(dir)).unwrap();
    println!("holding");
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
}

#[test]
fn another_app_is_refused() {
    let dir = temp_dir("process");
    let mut child = spawn(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "child_holds_the_workspace",
                "--test-threads",
                "1",
                "--nocapture",
            ])
            .env(CHILD_DIR, &dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped()),
    );
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while !line.contains("holding") {
        line.clear();
        assert!(stdout.read_line(&mut line).unwrap() > 0, "the child ended");
    }
    let error = open_workspace(&dir).unwrap_err();
    assert!(
        matches!(error, StoreError::WorkspaceInUse { .. }),
        "{error}"
    );

    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    open_workspace(&dir).unwrap();
}

#[test]
fn a_broken_or_newer_index_is_refused_and_kept() {
    let cases = [
        (
            "{\n  \"version\": 1,\n  \"tabs\": [\n",
            "EOF while parsing",
            4,
        ),
        ("{\"tabs\": []}", "`version` is missing", 1),
        (
            "{\"version\": \"1\"}",
            "`version` must be a whole number",
            1,
        ),
        (
            "{\"version\": 1, \"tabs\": [\n  {\"id\": \"5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10\", \"kind\": \"file\"}\n]}",
            "a file tab needs `path`",
            // Checked once the whole tab is read: the position is just after it.
            3,
        ),
        (
            "{\"version\": 1, \"tabs\": [\n  {\"id\": \"x\", \"kind\": \"draft\", \"title\": \"Q\"}\n]}",
            "UUID",
            2,
        ),
        (
            "{\"version\": 1, \"tabs\": [\n  {\"id\": \"5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10\", \"kind\": \"chart\"}\n]}",
            "unknown variant `chart`",
            2,
        ),
        (
            "{\"version\": 1, \"tabs\": [\n  {\"id\": \"5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10\", \"kind\": \"table\", \"relation\": \"orders\"}\n]}",
            "a table tab needs `namespace`",
            3,
        ),
        (
            "{\"version\": 1, \"tabs\": [\n  {\"id\": \"5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10\", \"kind\": \"table\", \"namespace\": \"public\"}\n]}",
            "a table tab needs `relation`",
            3,
        ),
        (
            "{\"version\": 1, \"tabs\": [\n  {\"id\": \"5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10\", \"kind\": \"query\", \"title\": \"Query 1\"}\n]}",
            "a query tab needs `query`",
            3,
        ),
        (
            "{\"version\": 1, \"tabs\": [\n  {\"id\": \"5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10\", \"kind\": \"query\", \"query\": \"Query 1\"}\n]}",
            "UUID",
            2,
        ),
    ];
    for (i, (text, message, line)) in cases.into_iter().enumerate() {
        let dir = temp_dir(&format!("broken-{i}"));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("workspace.json");
        fs::write(&path, text).unwrap();
        let error = open_workspace(&dir).unwrap_err();
        let StoreError::Invalid {
            line: found,
            message: said,
            ..
        } = &error
        else {
            panic!("{text}: {error}");
        };
        assert!(said.contains(message), "{text}: {error}");
        assert_eq!(*found, line, "{text}: {error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    let dir = temp_dir("newer");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("workspace.json"),
        "{\"version\": 2, \"panes\": {}}",
    )
    .unwrap();
    let error = open_workspace(&dir).unwrap_err();
    assert!(
        matches!(error, StoreError::Newer { found: 2, .. }),
        "{error}"
    );
    assert!(error.to_string().contains("newer querydo"), "{error}");
}

#[test]
fn renaming_a_connection_leaves_the_tab_on_it() {
    // A tab names its connection by id, as `connections.toml` does.
    let id = ConnectionId::new();
    let mut tab = Tab::new(
        TabId::new(),
        TabKind::Draft {
            title: "Query 1".to_owned(),
        },
    );
    tab.connection = Some(id);
    let text = serde_json::to_string(&tab).unwrap();
    assert!(text.contains(&format!("\"connection\":\"{id}\"")), "{text}");
}

const DATA_DIR_CHILD: &str = "QD_WORKSPACE_TEST_DATA_DIR_CHILD";

/// Run by `qd_data_dir_moves_the_workspace` with `QD_DATA_DIR` set; does nothing alone.
#[test]
fn child_opens_the_default_workspace() {
    if std::env::var_os(DATA_DIR_CHILD).is_none() {
        return;
    }
    let dir = data_dir().unwrap();
    assert_eq!(
        Some(dir.as_os_str()),
        std::env::var_os("QD_DATA_DIR").as_deref()
    );
    let (workspace, _) = Workspace::open_default().unwrap();
    assert_eq!(workspace.dir(), dir.join("workspace"));
    workspace.save_index(&WorkspaceIndex::default()).unwrap();
}

#[test]
fn qd_data_dir_moves_the_workspace() {
    let dir = temp_dir("data-dir");
    let data = dir.parent().unwrap();
    let status = spawn(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child_opens_the_default_workspace"])
            .env(DATA_DIR_CHILD, "1")
            .env("QD_DATA_DIR", data)
            .stdout(Stdio::null()),
    )
    .wait()
    .unwrap();
    assert!(status.success());
    assert!(dir.join("workspace.json").exists());
}
