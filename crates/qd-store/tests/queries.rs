//! The query store of the desktop app.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, PoisonError, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use qd_core::ConnectionConfig;
use qd_store::{
    AddOptions, ConnectionId, ConnectionStore, MAX_QUERY_NAME_CHARS, MemorySecrets, Prompt,
    QueryId, QueryStore, SavedQuery, StoreError, Tab, TabId, TabKind, Workspace, WorkspaceIndex,
    data_dir,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("qd-queries-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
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

fn open_queries(dir: impl Into<PathBuf>) -> Result<QueryStore, StoreError> {
    let _turn = CHILDREN.read().unwrap_or_else(PoisonError::into_inner);
    QueryStore::open(dir)
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn names(store: &QueryStore) -> Vec<String> {
    store.list().into_iter().map(|query| query.name).collect()
}

/// Times in the store are whole milliseconds; this makes two changes land on different ones.
fn tick() {
    thread::sleep(Duration::from_millis(3));
}

#[test]
fn a_new_store_is_empty_and_private() {
    let dir = temp_dir("new").join("queries");
    let store = open_queries(&dir).unwrap();
    assert_eq!(store.dir(), dir);
    assert!(store.list().is_empty());
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&dir.join("queries.lock")), 0o600);
    assert_eq!(files(&dir), ["queries.lock"], "opening writes no index");
}

#[test]
fn a_query_is_saved_and_read_back() {
    let dir = temp_dir("saved");
    let connection = ConnectionId::new();
    let text = "select 'Ω', 'velký sklad' as n;\r\n-- no newline at the end";
    let store = open_queries(&dir).unwrap();
    let before = SystemTime::now() - Duration::from_millis(1);
    let query = store
        .create(QueryId::new(), "Query 1", Some(connection), text)
        .unwrap();
    assert_eq!(query.name, "Query 1");
    assert_eq!(query.connection, Some(connection));
    assert_eq!(query.created, query.modified);
    assert!(query.created >= before && query.created <= SystemTime::now());
    assert!(!query.blank);
    let path = store.text_path(query.id);
    assert_eq!(path, dir.join(format!("{}.sql", query.id)));
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&dir.join("queries.json")), 0o600);
    assert_eq!(store.read_text(query.id).unwrap(), text);
    assert_eq!(store.get(query.id), Some(query.clone()));
    drop(store);

    let store = open_queries(&dir).unwrap();
    assert_eq!(store.list(), std::slice::from_ref(&query));
    assert_eq!(store.read_text(query.id).unwrap(), text);

    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("queries.json")).unwrap()).unwrap();
    assert_eq!(json["version"], 1);
    let saved = &json["queries"][0];
    assert_eq!(saved["id"], query.id.to_string());
    assert_eq!(saved["name"], "Query 1");
    assert_eq!(saved["connection"], connection.to_string());
    let millis = query
        .created
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();
    assert_eq!(saved["created_ms"].as_u64().map(u128::from), Some(millis));
    assert_eq!(saved["modified_ms"], saved["created_ms"]);
    assert!(
        !fs::read_to_string(dir.join("queries.json"))
            .unwrap()
            .contains("select"),
        "the text is not in the index"
    );

    store.create(QueryId::new(), "Query 2", None, "").unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("queries.json")).unwrap()).unwrap();
    assert_eq!(json["queries"][1]["name"], "Query 2");
    assert!(
        json["queries"][1].get("connection").is_none(),
        "no connection, no key"
    );
}

const SAMPLE_JSON: &str = r#"{
  "version": 1,
  "queries": [
    {
      "id": "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10",
      "name": "Order 42 items",
      "connection": "0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42",
      "created_ms": 1765090800000,
      "modified_ms": 1765094400123,
      "pinned": true
    },
    {
      "id": "a9170b6c-3f2d-4e8a-8b1c-7d5e6f4a3b21",
      "name": "Status check",
      "created_ms": 1765000000000,
      "modified_ms": 1765000000000
    }
  ],
  "folders": []
}
"#;

#[test]
fn the_index_reads_as_documented_and_keeps_unknown_keys() {
    let dir = temp_dir("sample");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("queries.json"), SAMPLE_JSON).unwrap();
    let store = open_queries(&dir).unwrap();
    let queries = store.list();
    assert_eq!(names(&store), ["Order 42 items", "Status check"]);
    let first = &queries[0];
    assert_eq!(
        first.id,
        "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10".parse().unwrap()
    );
    assert_eq!(
        first.connection,
        Some("0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42".parse().unwrap())
    );
    assert_eq!(
        first.created,
        UNIX_EPOCH + Duration::from_millis(1_765_090_800_000)
    );
    assert_eq!(
        first.modified,
        UNIX_EPOCH + Duration::from_millis(1_765_094_400_123)
    );
    assert_eq!(queries[1].connection, None);
    assert!(queries.iter().all(|query| query.blank), "no text files yet");

    store.rename(queries[1].id, "Status check 2").unwrap();
    assert_eq!(
        fs::read_to_string(dir.join("queries.json")).unwrap(),
        SAMPLE_JSON.replace("\"Status check\"", "\"Status check 2\"")
    );
}

#[test]
fn a_text_change_moves_the_query_up_and_the_same_text_writes_nothing() {
    let dir = temp_dir("modified");
    let store = open_queries(&dir).unwrap();
    let first = store
        .create(QueryId::new(), "First", None, "select 1")
        .unwrap();
    tick();
    let second = store
        .create(QueryId::new(), "Second", None, "select 2")
        .unwrap();
    assert_eq!(names(&store), ["Second", "First"]);
    tick();
    let changed = store.save_text(first.id, "select 10").unwrap();
    assert!(changed.modified > first.modified);
    assert_eq!(changed.created, first.created);
    assert_eq!(names(&store), ["First", "Second"]);
    assert_eq!(store.read_text(first.id).unwrap(), "select 10");

    let text_inode = fs::metadata(store.text_path(second.id)).unwrap().ino();
    let index_inode = fs::metadata(dir.join("queries.json")).unwrap().ino();
    tick();
    let same = store.save_text(second.id, "select 2").unwrap();
    assert_eq!(same, second);
    assert_eq!(
        fs::metadata(store.text_path(second.id)).unwrap().ino(),
        text_inode
    );
    assert_eq!(
        fs::metadata(dir.join("queries.json")).unwrap().ino(),
        index_inode
    );
    assert_eq!(names(&store), ["First", "Second"]);
    drop(store);
    let store = open_queries(&dir).unwrap();
    assert_eq!(store.get(first.id).unwrap().modified, changed.modified);
}

#[test]
fn renaming_keeps_the_time_and_takes_any_name_people_use() {
    let dir = temp_dir("rename");
    let store = open_queries(&dir).unwrap();
    let query = store
        .create(QueryId::new(), "Query 3", None, "select 1")
        .unwrap();
    tick();
    for name in [
        "Order 42 items",
        "Báo cáo doanh thu",
        "注文",
        "-- not a flag",
        &"x".repeat(MAX_QUERY_NAME_CHARS),
    ] {
        let renamed = store.rename(query.id, name).unwrap();
        assert_eq!(renamed.name, name);
        assert_eq!(renamed.modified, query.modified, "{name}");
    }
    let twin = store.create(QueryId::new(), "Twin", None, "").unwrap();
    store.rename(query.id, "Twin").unwrap();
    assert_eq!(store.get(twin.id).unwrap().name, "Twin");
    assert_eq!(store.get(query.id).unwrap().name, "Twin");
    drop(store);
    let store = open_queries(&dir).unwrap();
    assert_eq!(names(&store), ["Twin", "Twin"]);
    assert_eq!(store.get(query.id).unwrap().modified, query.modified);
}

#[test]
fn a_bad_name_says_why_and_changes_nothing() {
    let dir = temp_dir("bad-name");
    let store = open_queries(&dir).unwrap();
    let query = store
        .create(QueryId::new(), "Query 1", None, "select 1")
        .unwrap();
    let index = fs::read(dir.join("queries.json")).unwrap();
    let too_long = "x".repeat(MAX_QUERY_NAME_CHARS + 1);
    for (name, said) in [
        ("", "must not be empty"),
        (" Query", "space"),
        ("Query\t", "space"),
        (too_long.as_str(), "128"),
        ("a\nb", "control"),
    ] {
        let error = store.rename(query.id, name).unwrap_err();
        assert!(matches!(error, StoreError::InvalidQueryName(_)), "{error}");
        let text = error.to_string();
        assert!(text.starts_with("the query name "), "{text}");
        assert!(text.contains(said), "{name:?}: {text}");
        let error = store
            .create(QueryId::new(), name, None, "select 2")
            .unwrap_err();
        assert!(matches!(error, StoreError::InvalidQueryName(_)), "{error}");
    }
    assert_eq!(fs::read(dir.join("queries.json")).unwrap(), index);
    assert_eq!(store.list(), [query]);
    assert_eq!(files(&dir).len(), 3, "the lock, the index, one text");
}

#[test]
fn a_query_moves_to_another_connection() {
    let dir = temp_dir("connection");
    let orders = ConnectionId::new();
    let billing = ConnectionId::new();
    let store = open_queries(&dir).unwrap();
    let query = store
        .create(QueryId::new(), "Query 1", Some(orders), "select 1")
        .unwrap();
    store
        .create(QueryId::new(), "Query 2", Some(orders), "select 2")
        .unwrap();
    assert_eq!((store.count_for(orders), store.count_for(billing)), (2, 0));
    tick();
    let moved = store.set_connection(query.id, Some(billing)).unwrap();
    assert_eq!(moved.connection, Some(billing));
    assert_eq!(moved.modified, query.modified);
    assert_eq!((store.count_for(orders), store.count_for(billing)), (1, 1));
    drop(store);
    let store = open_queries(&dir).unwrap();
    assert_eq!(store.get(query.id).unwrap().connection, Some(billing));
    let none = store.set_connection(query.id, None).unwrap();
    assert_eq!(none.connection, None);
    assert_eq!(store.count_for(billing), 0);
    drop(store);
    let store = open_queries(&dir).unwrap();
    assert_eq!(store.get(query.id).unwrap().connection, None);
}

#[test]
fn deleting_a_connection_leaves_its_queries() {
    let dir = temp_dir("deleted-connection");
    let connections = ConnectionStore::new(dir.join("config"), Arc::new(MemorySecrets::default()));
    let config = ConnectionConfig::from_url("postgres://me@localhost/orders")
        .unwrap()
        .0;
    let saved = connections
        .add(
            "orders-dev",
            &config,
            AddOptions::default(),
            None,
            Prompt::Never,
        )
        .unwrap();
    let store = open_queries(dir.join("queries")).unwrap();
    let query = store
        .create(QueryId::new(), "Status check", Some(saved.id), "select 1")
        .unwrap();
    connections.remove("orders-dev", Prompt::Never).unwrap();
    assert!(connections.list().unwrap().connections.is_empty());
    assert_eq!(store.get(query.id).unwrap().connection, Some(saved.id));
    assert_eq!(
        store.count_for(saved.id),
        1,
        "for the Delete Connection dialog"
    );
    drop(store);
    let store = open_queries(dir.join("queries")).unwrap();
    assert_eq!(store.list(), std::slice::from_ref(&query));
    assert_eq!(store.read_text(query.id).unwrap(), "select 1");
}

#[test]
fn a_query_without_text_is_blank_and_not_counted() {
    let dir = temp_dir("blank");
    let connection = ConnectionId::new();
    let store = open_queries(&dir).unwrap();
    let empty = store
        .create(QueryId::new(), "Query 1", Some(connection), "")
        .unwrap();
    let spaces = store
        .create(
            QueryId::new(),
            "Query 2",
            Some(connection),
            " \n\t\r\n\u{3000}",
        )
        .unwrap();
    let text = store
        .create(QueryId::new(), "Query 3", Some(connection), "select 1")
        .unwrap();
    assert!(empty.blank && spaces.blank && !text.blank);
    assert_eq!(store.count_for(connection), 1);
    assert!(!store.save_text(empty.id, "select 2").unwrap().blank);
    assert!(store.save_text(text.id, "   ").unwrap().blank);
    assert_eq!(store.count_for(connection), 1);
    drop(store);

    // Read from the files when the store opens.
    fs::write(dir.join(format!("{}.sql", spaces.id)), "select 3").unwrap();
    fs::remove_file(dir.join(format!("{}.sql", empty.id))).unwrap();
    fs::write(dir.join(format!("{}.sql", text.id)), b"select '\xff'").unwrap();
    let store = open_queries(&dir).unwrap();
    assert!(store.get(empty.id).unwrap().blank, "no file");
    assert_eq!(store.read_text(empty.id).unwrap(), "");
    assert!(!store.get(spaces.id).unwrap().blank);
    assert!(!store.get(text.id).unwrap().blank, "not UTF-8 is not blank");
    let error = store.read_text(text.id).unwrap_err();
    assert!(matches!(error, StoreError::Io { .. }), "{error}");
    assert_eq!(store.count_for(connection), 2);
}

#[test]
fn a_deleted_query_leaves_nothing_behind() {
    let dir = temp_dir("delete");
    let store = open_queries(&dir).unwrap();
    let secret = "select 'deleted-text-7f3a'";
    let gone = store.create(QueryId::new(), "Gone", None, secret).unwrap();
    let kept = store
        .create(QueryId::new(), "Kept", None, "select 1")
        .unwrap();
    assert!(store.delete(gone.id).unwrap());
    assert!(!store.delete(gone.id).unwrap());
    assert_eq!(store.get(gone.id), None);
    assert_eq!(names(&store), ["Kept"]);
    assert!(!store.text_path(gone.id).exists());
    for name in files(&dir) {
        let bytes = fs::read(dir.join(&name)).unwrap();
        assert!(
            !String::from_utf8_lossy(&bytes).contains("deleted-text-7f3a"),
            "{name}"
        );
        assert!(!name.contains(&gone.id.to_string()), "{name}");
    }
    drop(store);
    let store = open_queries(&dir).unwrap();
    assert_eq!(store.list(), [kept]);
}

#[test]
fn an_unknown_query_is_not_found() {
    let dir = temp_dir("unknown");
    let store = open_queries(&dir).unwrap();
    let id = QueryId::new();
    assert_eq!(store.get(id), None);
    let errors = [
        store.read_text(id).unwrap_err(),
        store.save_text(id, "select 1").unwrap_err(),
        store.rename(id, "Query 1").unwrap_err(),
        store.set_connection(id, None).unwrap_err(),
    ];
    for error in errors {
        assert!(
            matches!(error, StoreError::QueryNotFound(found) if found == id),
            "{error}"
        );
        assert_eq!(error.to_string(), format!("no saved query with id {id}"));
    }
    assert_eq!(files(&dir), ["queries.lock"]);
}

/// The desktop picks the id of a new tab's query before the store writes it.
#[test]
fn a_query_takes_the_id_it_is_given_once() {
    let dir = temp_dir("given-id");
    let store = open_queries(&dir).unwrap();
    let id = QueryId::new();
    let query = store.create(id, "Query 1", None, "select 1").unwrap();
    assert_eq!(query.id, id);
    assert_eq!(store.text_path(id), dir.join(format!("{id}.sql")));
    let index = fs::read(dir.join("queries.json")).unwrap();

    let error = store.create(id, "Query 2", None, "select 2").unwrap_err();
    assert!(
        matches!(error, StoreError::QueryExists(found) if found == id),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        format!("a saved query with id {id} already exists")
    );
    assert_eq!(store.read_text(id).unwrap(), "select 1", "the text stays");
    assert_eq!(fs::read(dir.join("queries.json")).unwrap(), index);
    assert_eq!(store.list(), std::slice::from_ref(&query));

    store.delete(id).unwrap();
    let again = store.create(id, "Query 3", None, "select 3").unwrap();
    assert_eq!(again.id, id, "a deleted id can be used again");
    drop(store);
    let store = open_queries(&dir).unwrap();
    assert_eq!(names(&store), ["Query 3"]);
    let error = store.create(id, "Query 4", None, "").unwrap_err();
    assert!(matches!(error, StoreError::QueryExists(_)), "{error}");
    assert_eq!(store.read_text(id).unwrap(), "select 3");
}

#[test]
fn a_broken_or_newer_index_is_refused_and_kept() {
    let id = "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10";
    let cases = [
        (
            "{\n  \"version\": 1,\n  \"queries\": [\n".to_owned(),
            "EOF while parsing",
            4,
        ),
        ("{\"queries\": []}".to_owned(), "`version` is missing", 1),
        (
            "{\"version\": \"1\"}".to_owned(),
            "`version` must be a whole number",
            1,
        ),
        ("{\"version\": 0}".to_owned(), "`version` is unknown", 1),
        (
            "{\"version\": 1, \"queries\": {}}".to_owned(),
            "invalid type: map, expected a sequence",
            1,
        ),
        (
            "{\"version\": 1, \"queries\": [\n  {\"name\": \"Query 1\"}\n]}".to_owned(),
            "missing field `id`",
            2,
        ),
        (
            format!("{{\"version\": 1, \"queries\": [\n  {{\"id\": \"{id}\"}}\n]}}"),
            "missing field `name`",
            2,
        ),
        (
            "{\"version\": 1, \"queries\": [\n  {\"id\": \"x\", \"name\": \"Q\"}\n]}".to_owned(),
            "UUID",
            2,
        ),
        (
            format!(
                "{{\"version\": 1, \"queries\": [\n  {{\"id\": \"{id}\", \"name\": \"Q\", \"modified_ms\": \"today\"}}\n]}}"
            ),
            "invalid type: string \"today\", expected u64",
            2,
        ),
        (
            format!(
                "{{\"version\": 1, \"queries\": [\n  {{\"id\": \"{id}\", \"name\": \"Q\", \"connection\": 7}}\n]}}"
            ),
            "invalid type",
            2,
        ),
    ];
    for (i, (text, message, line)) in cases.into_iter().enumerate() {
        let dir = temp_dir(&format!("broken-{i}"));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("queries.json");
        fs::write(&path, &text).unwrap();
        let error = open_queries(&dir).unwrap_err();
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
        assert_eq!(files(&dir), ["queries.json", "queries.lock"]);
    }

    let dir = temp_dir("newer");
    fs::create_dir_all(&dir).unwrap();
    let newer = "{\"version\": 2, \"folders\": {}}";
    fs::write(dir.join("queries.json"), newer).unwrap();
    let error = open_queries(&dir).unwrap_err();
    assert!(
        matches!(error, StoreError::Newer { found: 2, .. }),
        "{error}"
    );
    assert!(error.to_string().contains("newer querydo"), "{error}");
    assert_eq!(fs::read_to_string(dir.join("queries.json")).unwrap(), newer);
}

#[test]
fn a_query_listed_twice_is_one_query() {
    let dir = temp_dir("twice");
    fs::create_dir_all(&dir).unwrap();
    let id = "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10";
    fs::write(
        dir.join("queries.json"),
        format!(
            "{{\"version\": 1, \"queries\": [{{\"id\": \"{id}\", \"name\": \"First\"}}, {{\"id\": \"{id}\", \"name\": \"Second\"}}]}}"
        ),
    )
    .unwrap();
    fs::write(dir.join(format!("{id}.sql")), "select 1").unwrap();
    let store = open_queries(&dir).unwrap();
    assert_eq!(names(&store), ["First"]);
    store.save_text(id.parse().unwrap(), "select 2").unwrap();
    assert!(
        !fs::read_to_string(dir.join("queries.json"))
            .unwrap()
            .contains("Second")
    );
}

#[test]
fn a_second_open_in_this_process_is_refused() {
    let dir = temp_dir("lock");
    let first = open_queries(&dir).unwrap();
    let error = open_queries(&dir).unwrap_err();
    let StoreError::WorkspaceInUse { path } = &error else {
        panic!("{error}");
    };
    assert_eq!(path, &dir);
    assert!(
        error
            .to_string()
            .ends_with("is in use by another running querydo"),
        "{error}"
    );
    drop(first);
    open_queries(&dir).unwrap();
}

const CHILD_DIR: &str = "QD_QUERIES_TEST_CHILD_DIR";

/// Run by `another_app_is_refused` in a child process; does nothing alone. Holds the store
/// until its stdin closes.
#[test]
fn child_holds_the_store() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let _store = open_queries(PathBuf::from(dir)).unwrap();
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
                "child_holds_the_store",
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
    let error = open_queries(&dir).unwrap_err();
    assert!(
        matches!(error, StoreError::WorkspaceInUse { .. }),
        "{error}"
    );
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    open_queries(&dir).unwrap();
}

#[test]
fn threads_take_turns() {
    fn shared<T: Send + Sync>(_: &T) {}
    let dir = temp_dir("threads");
    let store = Arc::new(open_queries(&dir).unwrap());
    shared(&*store);
    let workers: Vec<_> = (0..8)
        .map(|worker| {
            let store = store.clone();
            thread::spawn(move || {
                for i in 0..25 {
                    let query = store
                        .create(QueryId::new(), &format!("Query {worker}-{i}"), None, "")
                        .unwrap();
                    store
                        .save_text(query.id, &format!("select {worker}, {i}"))
                        .unwrap();
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(store.list().len(), 200);
    drop(store);
    let store = open_queries(&dir).unwrap();
    assert_eq!(store.list().len(), 200);
    assert!(store.list().iter().all(|query| !query.blank));
    assert_eq!(files(&dir).len(), 202, "no temporary file is left");
}

#[test]
fn a_failed_write_changes_nothing() {
    let dir = temp_dir("read-only");
    let store = open_queries(&dir).unwrap();
    let query = store
        .create(QueryId::new(), "Query 1", None, "select 1")
        .unwrap();
    let index = fs::read(dir.join("queries.json")).unwrap();
    set_mode(&dir, 0o500);
    let results = [
        store
            .create(QueryId::new(), "Query 2", None, "select 2")
            .map(|_| ()),
        store.save_text(query.id, "select 3").map(|_| ()),
        store.rename(query.id, "Renamed").map(|_| ()),
        store.delete(query.id).map(|_| ()),
    ];
    set_mode(&dir, 0o700);
    for result in results {
        let error = result.unwrap_err();
        assert!(matches!(error, StoreError::Io { .. }), "{error}");
    }
    assert_eq!(store.list(), std::slice::from_ref(&query));
    assert_eq!(store.read_text(query.id).unwrap(), "select 1");
    assert_eq!(fs::read(dir.join("queries.json")).unwrap(), index);
    assert_eq!(files(&dir).len(), 3);
}

fn draft(title: &str, connection: Option<ConnectionId>) -> Tab {
    let mut tab = Tab::new(
        TabId::new(),
        TabKind::Draft {
            title: title.to_owned(),
        },
    );
    tab.connection = connection;
    tab
}

fn query_of(tab: &Tab) -> QueryId {
    match tab.kind {
        TabKind::Query { query } => query,
        ref kind => panic!("not a query tab: {kind:?}"),
    }
}

/// Four drafts (text, empty file, no file, a title with spaces), a file tab with unsaved text
/// and a table tab.
fn old_workspace(root: &Path) -> (Workspace, WorkspaceIndex, ConnectionId) {
    let connection = ConnectionId::new();
    let (workspace, _) = open_workspace(root.join("workspace")).unwrap();
    let mut text = draft("Query 4", Some(connection));
    text.cursor = 7;
    let empty = draft("Query 5", Some(connection));
    let no_file = draft("Query 6", None);
    let spaced = draft(" Query 7 ", None);
    let file = Tab::new(
        TabId::new(),
        TabKind::File {
            path: root.join("report.sql"),
            unsaved: true,
            seen: None,
        },
    );
    let table = Tab::new(
        TabId::new(),
        TabKind::Table {
            namespace: "public".into(),
            relation: "orders".into(),
            relation_kind: qd_core::RelationKind::Table,
            page: Default::default(),
            part: Default::default(),
            filter: String::new(),
            order: String::new(),
        },
    );
    workspace
        .save_tab(text.id, "select * from orders;\n")
        .unwrap();
    let edited = UNIX_EPOCH + Duration::from_millis(1_765_000_000_123);
    File::options()
        .write(true)
        .open(workspace.tab_path(text.id))
        .unwrap()
        .set_modified(edited)
        .unwrap();
    workspace.save_tab(empty.id, "").unwrap();
    workspace.save_tab(spaced.id, "select 7").unwrap();
    workspace.save_tab(file.id, "select 'unsaved'").unwrap();
    let mut index = WorkspaceIndex::default();
    index.active = Some(empty.id);
    index.tabs = vec![text, file, empty, table, no_file, spaced];
    workspace.save_index(&index).unwrap();
    (workspace, index, connection)
}

#[test]
fn drafts_become_queries() {
    let root = temp_dir("move");
    let (workspace, mut index, connection) = old_workspace(&root);
    let before = index.clone();
    let store = open_queries(root.join("queries")).unwrap();
    assert_eq!(store.move_drafts(&workspace, &mut index).unwrap(), 4);

    assert_eq!(index.active, before.active);
    assert_eq!(index.tabs.len(), 6);
    for (tab, old) in index.tabs.iter().zip(&before.tabs) {
        assert_eq!(
            (tab.id, tab.connection, tab.cursor),
            (old.id, old.connection, old.cursor)
        );
        match &old.kind {
            TabKind::Draft { .. } => assert_eq!(query_of(tab).to_string(), tab.id.to_string()),
            kind => assert_eq!(&tab.kind, kind),
        }
    }
    let (_, on_disk) = {
        drop(workspace);
        open_workspace(root.join("workspace")).unwrap()
    };
    assert_eq!(on_disk, index, "workspace.json is saved");

    let [text, _, empty, _, no_file, spaced] = &index.tabs[..] else {
        panic!();
    };
    let get = |tab: &Tab| store.get(query_of(tab)).unwrap();
    let saved = get(text);
    assert_eq!(saved.name, "Query 4");
    assert_eq!(saved.connection, Some(connection));
    let edited = UNIX_EPOCH + Duration::from_millis(1_765_000_000_123);
    assert_eq!((saved.created, saved.modified), (edited, edited));
    assert_eq!(
        store.read_text(saved.id).unwrap(),
        "select * from orders;\n"
    );
    assert!(!saved.blank);
    assert_eq!(get(empty).name, "Query 5");
    assert!(get(empty).blank && get(no_file).blank);
    assert_eq!(get(no_file).connection, None);
    assert_eq!(get(spaced).name, " Query 7 ", "a title is kept as it was");
    assert_eq!(store.count_for(connection), 1);

    let tabs = root.join("workspace").join("tabs");
    assert_eq!(
        files(&tabs),
        [format!("{}.sql", index.tabs[1].id)],
        "only the file tab keeps its unsaved text there"
    );

    let (workspace, mut again) = open_workspace(root.join("workspace")).unwrap();
    let queries = fs::read(root.join("queries").join("queries.json")).unwrap();
    let saved_index = fs::read(root.join("workspace").join("workspace.json")).unwrap();
    assert_eq!(store.move_drafts(&workspace, &mut again).unwrap(), 0);
    assert_eq!(again, index);
    assert_eq!(
        fs::read(root.join("queries").join("queries.json")).unwrap(),
        queries
    );
    assert_eq!(
        fs::read(root.join("workspace").join("workspace.json")).unwrap(),
        saved_index
    );
    assert_eq!(store.list().len(), 4);
}

#[test]
fn a_move_stopped_midway_finishes_next_time() {
    let root = temp_dir("stopped");
    let (workspace, mut index, _) = old_workspace(&root);
    let store = open_queries(root.join("queries")).unwrap();

    // Stopped after the queries were written, before workspace.json: the first draft's query
    // is there with older text.
    let mut copy = index.clone();
    store.move_drafts(&workspace, &mut copy).unwrap();
    workspace.save_index(&index).unwrap();
    for tab in &index.tabs {
        if let TabKind::Draft { .. } = tab.kind {
            workspace.save_tab(tab.id, "select 'newer'").unwrap();
        }
    }
    assert_eq!(store.move_drafts(&workspace, &mut index).unwrap(), 4);
    assert_eq!(store.list().len(), 4, "written over, not added twice");
    let first = query_of(&index.tabs[0]);
    assert_eq!(store.read_text(first).unwrap(), "select 'newer'");

    // Stopped after workspace.json, before the drafts' files went.
    let tabs = root.join("workspace").join("tabs");
    workspace
        .save_tab(index.tabs[0].id, "select 'left'")
        .unwrap();
    assert_eq!(files(&tabs).len(), 2);
    assert_eq!(store.move_drafts(&workspace, &mut index).unwrap(), 0);
    assert_eq!(files(&tabs), [format!("{}.sql", index.tabs[1].id)]);
    assert_eq!(store.read_text(first).unwrap(), "select 'newer'");
}

#[test]
fn a_failed_move_changes_nothing() {
    let root = temp_dir("move-fails");
    let (workspace, mut index, _) = old_workspace(&root);
    let before = index.clone();
    let tabs = root.join("workspace").join("tabs");
    let drafts = files(&tabs);
    let saved_index = fs::read(root.join("workspace").join("workspace.json")).unwrap();

    let queries = root.join("queries");
    let store = open_queries(&queries).unwrap();
    set_mode(&queries, 0o500);
    let error = store.move_drafts(&workspace, &mut index).unwrap_err();
    set_mode(&queries, 0o700);
    assert!(matches!(error, StoreError::Io { .. }), "{error}");
    assert_eq!(index, before);
    assert!(store.list().is_empty());
    assert_eq!(files(&tabs), drafts);

    // The queries are written but workspace.json is not.
    let folder = root.join("workspace");
    set_mode(&folder, 0o500);
    let error = store.move_drafts(&workspace, &mut index).unwrap_err();
    set_mode(&folder, 0o700);
    assert!(matches!(error, StoreError::Io { .. }), "{error}");
    assert_eq!(index, before);
    assert_eq!(files(&tabs), drafts);
    assert_eq!(
        fs::read(folder.join("workspace.json")).unwrap(),
        saved_index
    );

    assert_eq!(store.move_drafts(&workspace, &mut index).unwrap(), 4);
    assert_eq!(store.list().len(), 4);
}

#[test]
fn a_draft_that_is_not_utf8_moves_byte_for_byte() {
    let root = temp_dir("move-bytes");
    let (workspace, _) = open_workspace(root.join("workspace")).unwrap();
    let tab = draft("Query 1", None);
    fs::write(workspace.tab_path(tab.id), b"select '\x82\xa0';").unwrap();
    let mut index = WorkspaceIndex::default();
    index.tabs = vec![tab.clone()];
    let store = open_queries(root.join("queries")).unwrap();
    assert_eq!(store.move_drafts(&workspace, &mut index).unwrap(), 1);
    let id = query_of(&index.tabs[0]);
    assert_eq!(
        fs::read(store.text_path(id)).unwrap(),
        b"select '\x82\xa0';"
    );
    assert!(!store.get(id).unwrap().blank);
    assert!(!workspace.tab_path(tab.id).exists());
}

#[test]
fn a_saved_query_is_a_saved_query() {
    let query: SavedQuery = serde_json::from_str(
        r#"{"id": "5d2c0e4e-8c1f-4a57-9a39-0b3e9d6f2a10", "name": "Q", "note": "kept"}"#,
    )
    .unwrap();
    assert_eq!(query.created, UNIX_EPOCH, "missing times are 1970");
    let text = serde_json::to_string(&query).unwrap();
    assert!(text.contains("\"note\":\"kept\""), "{text}");
    assert!(!text.contains("blank"), "{text}");
}

const DATA_DIR_CHILD: &str = "QD_QUERIES_TEST_DATA_DIR_CHILD";

/// Run by `qd_data_dir_moves_the_queries` with `QD_DATA_DIR` set; does nothing alone.
#[test]
fn child_opens_the_default_store() {
    if std::env::var_os(DATA_DIR_CHILD).is_none() {
        return;
    }
    let dir = data_dir().unwrap();
    let store = QueryStore::open_default().unwrap();
    assert_eq!(store.dir(), dir.join("queries"));
    let _workspace = Workspace::open_default().unwrap();
    store
        .create(QueryId::new(), "Query 1", None, "select 1")
        .unwrap();
}

#[test]
fn qd_data_dir_moves_the_queries() {
    let data = temp_dir("data-dir");
    let status = spawn(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child_opens_the_default_store"])
            .env(DATA_DIR_CHILD, "1")
            .env("QD_DATA_DIR", &data)
            .stdout(Stdio::null()),
    )
    .wait()
    .unwrap();
    assert!(status.success());
    assert!(data.join("queries").join("queries.json").exists());
    assert!(data.join("workspace").join("workspace.lock").exists());
}

fn millis(time: Duration) -> String {
    format!("{:.2} ms", time.as_secs_f64() * 1e3)
}

/// Every save of a text writes `queries.json` too, and opening reads every text file to tell
/// which queries are blank: how long both take with 1,000 queries of 2 KB.
///
/// `cargo test -p qd-store --release --test queries -- --ignored --nocapture time_`
#[test]
#[ignore = "timing, run by hand in release"]
fn time_with_1_000_queries() {
    let dir = temp_dir("timing");
    let store = open_queries(&dir).unwrap();
    let text =
        "select o.id, o.total, c.name from orders o join customers c on c.id = o.customer_id\n"
            .repeat(24);
    let connections: Vec<ConnectionId> = (0..5).map(|_| ConnectionId::new()).collect();
    let ids: Vec<QueryId> = (0..1_000)
        .map(|n| {
            store
                .create(
                    QueryId::new(),
                    &format!("Query {n}"),
                    Some(connections[n % 5]),
                    &text,
                )
                .unwrap()
                .id
        })
        .collect();
    let index = fs::metadata(dir.join("queries.json")).unwrap().len();
    eprintln!(
        "1,000 queries, {} bytes of text each, queries.json {:.0} KB",
        text.len(),
        index as f64 / 1e3
    );
    drop(store);

    let mut opens = Vec::new();
    for _ in 0..5 {
        let started = Instant::now();
        let store = open_queries(&dir).unwrap();
        opens.push(started.elapsed());
        assert_eq!(store.list().len(), 1_000);
    }
    opens.sort();
    eprintln!("open: {} – {}", millis(opens[0]), millis(opens[4]));

    let store = open_queries(&dir).unwrap();
    let mut saves = Vec::new();
    for (n, id) in ids.iter().take(50).enumerate() {
        let started = Instant::now();
        store.save_text(*id, &format!("{text}-- {n}")).unwrap();
        saves.push(started.elapsed());
    }
    saves.sort();
    eprintln!(
        "save a text: median {}, slowest {}",
        millis(saves[25]),
        millis(saves[49])
    );
    let started = Instant::now();
    let listed = store.list();
    eprintln!("list: {}", millis(started.elapsed()));
    assert_eq!(listed.len(), 1_000);
}
