//! The query history in `history.sqlite`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use qd_core::{CollectionName, Database, DbKind, DocumentOrder, PointId, PointOrder, Similar};
use qd_store::{
    BulkWrite, ConnectionId, DocumentsAsked, DocumentsRead, DocumentsWrite, Entry, EntryKind,
    HistoryConnection, HistoryQuery, HistoryStore, IndexWrite, MAX_SAVED_SQL_BYTES, NewEntry,
    Omitted, PointsRead, Status, StoreError,
};
use serde_json::{Value, json};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("qd-history-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

/// The JSON of the first line, and what follows. `serde_json` writes the keys by name, or as they
/// were put in when another crate of the build asks for that, so the text itself is not compared.
fn head_and_rest(text: &str) -> (Value, String) {
    let (head, rest) = text.split_once('\n').unwrap();
    (serde_json::from_str(head).unwrap(), rest.to_owned())
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn at(second: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_764_000_000 + second)
}

fn entry(connection: ConnectionId, second: u64, sql: &str) -> NewEntry {
    NewEntry {
        connection_id: connection,
        connection_name: "local".to_owned(),
        db_kind: DbKind::Postgres.into(),
        started_at: at(second),
        duration: Duration::from_millis(12),
        status: Status::Ok,
        row_count: Some(3),
        error: None,
        sql: sql.to_owned(),
        script_run: None,
        kind: EntryKind::Statement,
    }
}

fn open(dir: &Path) -> HistoryStore {
    HistoryStore::open(dir.join("history.sqlite")).unwrap()
}

fn texts(entries: &[Entry]) -> Vec<&str> {
    entries
        .iter()
        .map(|entry| entry.sql.as_deref().unwrap_or("-"))
        .collect()
}

fn search(store: &HistoryStore, text: &str) -> Vec<String> {
    let query = HistoryQuery {
        text: text.to_owned(),
        ..HistoryQuery::default()
    };
    texts(&store.search(&query).unwrap())
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// The database file and its WAL, as bytes.
fn on_disk(dir: &Path) -> Vec<u8> {
    let mut bytes = fs::read(dir.join("history.sqlite")).unwrap();
    if let Ok(wal) = fs::read(dir.join("history.sqlite-wal")) {
        bytes.extend(wal);
    }
    bytes
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

#[test]
fn the_store_is_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<HistoryStore>();
}

#[test]
fn a_new_history_is_empty_and_private() {
    let dir = temp_dir("private");
    let data = dir.join("data");
    let store = open(&data);
    assert_eq!(mode(&data), 0o700);
    assert_eq!(mode(&data.join("history.sqlite")), 0o600);
    assert_eq!(store.count(None).unwrap(), 0);
    assert!(store.search(&HistoryQuery::default()).unwrap().is_empty());
    assert!(store.connections().unwrap().is_empty());
    store
        .record(entry(ConnectionId::new(), 1, "select 1"))
        .unwrap();
    for name in ["history.sqlite-wal", "history.sqlite-shm"] {
        assert_eq!(mode(&data.join(name)), 0o600, "{name}");
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn every_kind_of_database_is_read_back() {
    let dir = temp_dir("kinds");
    let store = open(&dir);
    let connection = ConnectionId::new();
    for (second, kind) in (1..).zip(Database::ALL) {
        store
            .record(NewEntry {
                db_kind: kind,
                ..entry(connection, second, "select 1")
            })
            .unwrap();
    }
    let mut kinds: Vec<Database> = store
        .search(&HistoryQuery::default())
        .unwrap()
        .iter()
        .map(|entry| entry.db_kind)
        .collect();
    kinds.reverse();
    assert_eq!(kinds, Database::ALL);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_entry_is_read_back_as_recorded() {
    let dir = temp_dir("read-back");
    let store = open(&dir);
    let connection = ConnectionId::new();
    let started_at = at(5) + Duration::from_micros(123_456);
    let id = store
        .record(NewEntry {
            connection_id: connection,
            connection_name: "shop on staging".to_owned(),
            db_kind: DbKind::MySql.into(),
            started_at,
            duration: Duration::from_micros(1_500_900),
            status: Status::Error,
            row_count: None,
            error: Some("1146 (42S02): Table 'shop.ordrs' doesn't exist".to_owned()),
            sql: "select * from ordrs".to_owned(),
            script_run: Some(7),
            kind: EntryKind::Statement,
        })
        .unwrap();
    let cancelled = store
        .record(NewEntry {
            status: Status::Cancelled,
            row_count: Some(0),
            db_kind: DbKind::Sqlite.into(),
            ..entry(connection, 6, "delete from t")
        })
        .unwrap();
    assert!(cancelled > id);
    let entries = store.search(&HistoryQuery::default()).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].id, cancelled);
    assert_eq!(entries[0].status, Status::Cancelled);
    assert_eq!(entries[0].db_kind, DbKind::Sqlite);
    assert_eq!(entries[0].row_count, Some(0));
    assert_eq!(
        entries[1],
        Entry {
            id,
            connection_id: connection,
            connection_name: "shop on staging".to_owned(),
            db_kind: DbKind::MySql.into(),
            started_at: at(5) + Duration::from_millis(123),
            duration: Duration::from_millis(1_500),
            status: Status::Error,
            row_count: None,
            error: Some("1146 (42S02): Table 'shop.ordrs' doesn't exist".to_owned()),
            sql: Some("select * from ordrs".to_owned()),
            omitted: None,
            sql_bytes: 19,
            script_run: Some(7),
            kind: EntryKind::Statement,
        }
    );
    drop(store);
    let store = open(&dir);
    assert_eq!(store.count(None).unwrap(), 2);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn search_matches_text_anywhere() {
    let dir = temp_dir("search");
    let store = open(&dir);
    let connection = ConnectionId::new();
    let statements = [
        "select * from orders where note like '50%'",
        "select * from orders where note like '500'",
        "select order_id from items",
        "select orderXid from items",
        r"select 'C:\temp' as path",
        r"select 'C:temp' as path",
        "SELECT * FROM Users",
        "select * from users",
        "select 'Één' as word",
    ];
    for (second, sql) in statements.iter().enumerate() {
        store.record(entry(connection, second as u64, sql)).unwrap();
    }
    assert_eq!(
        search(&store, "50%"),
        ["select * from orders where note like '50%'"]
    );
    assert_eq!(search(&store, "order_id"), ["select order_id from items"]);
    assert_eq!(search(&store, r"C:\t"), [r"select 'C:\temp' as path"]);
    assert_eq!(
        search(&store, "from users"),
        ["select * from users", "SELECT * FROM Users"]
    );
    // Only ASCII letters ignore their case.
    assert_eq!(search(&store, "één"), Vec::<String>::new());
    assert_eq!(search(&store, "Één"), ["select 'Één' as word"]);
    assert_eq!(search(&store, "nothing like this"), Vec::<String>::new());
    assert_eq!(search(&store, "").len(), statements.len());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn search_filters_by_connection_and_time() {
    let dir = temp_dir("filters");
    let store = open(&dir);
    let (a, b) = (ConnectionId::new(), ConnectionId::new());
    store.record(entry(a, 10, "select 'a old'")).unwrap();
    store.record(entry(b, 20, "select 'b old'")).unwrap();
    store.record(entry(a, 30, "select 'a new'")).unwrap();
    store.record(entry(b, 40, "select 'b new'")).unwrap();
    let query = |connection, since, text: &str| {
        let query = HistoryQuery {
            text: text.to_owned(),
            connection,
            since,
            ..HistoryQuery::default()
        };
        texts(&store.search(&query).unwrap())
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        query(Some(a), None, ""),
        ["select 'a new'", "select 'a old'"]
    );
    assert_eq!(
        query(None, Some(at(20)), ""),
        ["select 'b new'", "select 'a new'", "select 'b old'"]
    );
    assert_eq!(query(Some(b), Some(at(21)), "select"), ["select 'b new'"]);
    assert_eq!(
        query(Some(ConnectionId::new()), None, ""),
        Vec::<String>::new()
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn imports_are_their_own_kind_and_filter_apart() {
    let dir = temp_dir("entry-kinds");
    let store = open(&dir);
    let (a, b) = (ConnectionId::new(), ConnectionId::new());
    let import = |connection, second, sql: &str, status, rows| NewEntry {
        kind: EntryKind::Import,
        status,
        row_count: rows,
        ..entry(connection, second, sql)
    };
    store.record(entry(a, 10, "select 'a statement'")).unwrap();
    store
        .record(import(
            a,
            20,
            "-- Import orders.csv into public.orders · 3 rows",
            Status::Ok,
            Some(3),
        ))
        .unwrap();
    store.record(entry(b, 30, "select 'b statement'")).unwrap();
    store
        .record(NewEntry {
            error: Some("line 4, column amount: invalid input".to_owned()),
            ..import(b, 40, "-- Import items.csv into items", Status::Error, None)
        })
        .unwrap();
    store
        .record(import(
            a,
            50,
            "-- Import orders.csv into public.orders",
            Status::Cancelled,
            None,
        ))
        .unwrap();
    let query = |kind, connection, text: &str| {
        let query = HistoryQuery {
            text: text.to_owned(),
            connection,
            kinds: Option::into_iter(kind).collect(),
            ..HistoryQuery::default()
        };
        texts(&store.search(&query).unwrap())
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        query(Some(EntryKind::Import), None, ""),
        [
            "-- Import orders.csv into public.orders",
            "-- Import items.csv into items",
            "-- Import orders.csv into public.orders · 3 rows",
        ]
    );
    assert_eq!(
        query(Some(EntryKind::Statement), None, ""),
        ["select 'b statement'", "select 'a statement'"]
    );
    assert_eq!(query(None, None, "").len(), 5);
    assert_eq!(
        query(Some(EntryKind::Import), Some(b), ""),
        ["-- Import items.csv into items"]
    );
    assert_eq!(
        query(Some(EntryKind::Import), None, "3 rows"),
        ["-- Import orders.csv into public.orders · 3 rows"]
    );
    assert_eq!(
        query(Some(EntryKind::Statement), None, "Import"),
        Vec::<String>::new()
    );

    let imports = store
        .search(&HistoryQuery {
            kinds: vec![EntryKind::Import],
            ..HistoryQuery::default()
        })
        .unwrap();
    let kinds: Vec<_> = imports
        .iter()
        .map(|e| (e.kind, e.status, e.row_count))
        .collect();
    assert_eq!(
        kinds,
        [
            (EntryKind::Import, Status::Cancelled, None),
            (EntryKind::Import, Status::Error, None),
            (EntryKind::Import, Status::Ok, Some(3)),
        ]
    );
    assert_eq!(
        imports[1].error.as_deref(),
        Some("line 4, column amount: invalid input")
    );
    let next = store
        .search(&HistoryQuery {
            kinds: vec![EntryKind::Import],
            after: Some(imports[0].cursor()),
            limit: 1,
            ..HistoryQuery::default()
        })
        .unwrap();
    assert_eq!(texts(&next), ["-- Import items.csv into items"]);
    drop(store);
    let store = open(&dir);
    assert_eq!(store.count(None).unwrap(), 5);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_copy_is_its_own_kind_and_unknown_kinds_are_skipped() {
    let dir = temp_dir("copy-kind");
    let store = open(&dir);
    let target = ConnectionId::new();
    let copy = "-- Copy 2 tables from shop-staging (public) into public: customers, orders \
                · 4,218,271 rows · 1 failed";
    store.record(entry(target, 10, "select 'before'")).unwrap();
    store
        .record(NewEntry {
            kind: EntryKind::Copy,
            status: Status::Error,
            row_count: Some(4_218_271),
            ..entry(target, 20, copy)
        })
        .unwrap();
    store.record(entry(target, 40, "select 'after'")).unwrap();
    drop(store);

    // A later querydo may add kinds; this one leaves their entries out instead of failing.
    let file = rusqlite::Connection::open(dir.join("history.sqlite")).unwrap();
    for second in [30, 50] {
        file.execute(
            "insert into entries (connection_id, connection_name, db_kind, started_at, \
             duration_ms, status, sql, sql_bytes, kind) \
             values (?1, 'local', 'postgres', ?2, 1, 'ok', '-- Something new', 16, 'later')",
            rusqlite::params![
                target.to_string(),
                at(second).duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
            ],
        )
        .unwrap();
    }
    drop(file);

    let store = open(&dir);
    let query = |kind, after, limit| HistoryQuery {
        kinds: Option::into_iter(kind).collect(),
        after,
        limit,
        ..HistoryQuery::default()
    };
    let all = store.search(&query(None, None, 200)).unwrap();
    assert_eq!(texts(&all), ["select 'after'", copy, "select 'before'"]);
    assert_eq!(
        (all[1].kind, all[1].status, all[1].row_count),
        (EntryKind::Copy, Status::Error, Some(4_218_271))
    );
    let copies = store
        .search(&query(Some(EntryKind::Copy), None, 200))
        .unwrap();
    assert_eq!(texts(&copies), [copy]);
    assert_eq!(
        texts(
            &store
                .search(&query(Some(EntryKind::Import), None, 200))
                .unwrap()
        ),
        Vec::<&str>::new()
    );
    // Skipped entries do not shorten a page: the next one starts where this one stopped.
    let first = store.search(&query(None, None, 1)).unwrap();
    assert_eq!(texts(&first), ["select 'after'"]);
    let second = store
        .search(&query(None, Some(first[0].cursor()), 1))
        .unwrap();
    assert_eq!(texts(&second), [copy]);
    let search = |text: &str| {
        store
            .search(&HistoryQuery {
                text: text.to_owned(),
                ..HistoryQuery::default()
            })
            .unwrap()
            .len()
    };
    assert_eq!(search("Something new"), 0);
    assert_eq!(search("shop-staging"), 1);
    fs::remove_dir_all(&dir).unwrap();
}

/// `history.sqlite` as the first versions of querydo wrote it.
const VERSION_1: &str = "
pragma journal_mode = wal;
create table entries (
  id integer primary key,
  connection_id text not null,
  connection_name text not null,
  db_kind text not null,
  started_at integer not null,
  duration_ms integer not null,
  status text not null,
  row_count integer,
  error text,
  sql text,
  omitted text,
  sql_bytes integer not null,
  script_run integer
);
create index entries_time on entries (started_at);
create index entries_connection_time on entries (connection_id, started_at);
pragma user_version = 1;
";

fn version_1_file(path: &Path, connection: ConnectionId) {
    let old = rusqlite::Connection::open(path).unwrap();
    old.execute_batch(VERSION_1).unwrap();
    old.execute(
        "insert into entries (connection_id, connection_name, db_kind, started_at, duration_ms, \
         status, row_count, error, sql, omitted, sql_bytes, script_run) values \
         (?1, 'old', 'mysql', 1764000005000, 40, 'error', null, '1146: no table', \
         'select * from ordrs', null, 19, 3), \
         (?1, 'old', 'mysql', 1764000006000, 2, 'ok', 1, null, null, 'password', 40, null)",
        [connection.to_string()],
    )
    .unwrap();
}

fn user_version(path: &Path) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row("pragma user_version", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn a_version_1_history_is_upgraded_and_keeps_its_entries() {
    let dir = temp_dir("version-1");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("history.sqlite");
    let connection = ConnectionId::new();
    version_1_file(&path, connection);

    let store = HistoryStore::open(&path).unwrap();
    let entries = store.search(&HistoryQuery::default()).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].omitted, Some(Omitted::Password));
    assert_eq!(
        entries[1],
        Entry {
            id: entries[1].id,
            connection_id: connection,
            connection_name: "old".to_owned(),
            db_kind: DbKind::MySql.into(),
            started_at: at(5),
            duration: Duration::from_millis(40),
            status: Status::Error,
            row_count: None,
            error: Some("1146: no table".to_owned()),
            sql: Some("select * from ordrs".to_owned()),
            omitted: None,
            sql_bytes: 19,
            script_run: Some(3),
            kind: EntryKind::Statement,
        }
    );
    assert!(entries.iter().all(|e| e.kind == EntryKind::Statement));
    store
        .record(NewEntry {
            kind: EntryKind::Import,
            ..entry(connection, 7, "-- Import a.csv into t · 1 rows")
        })
        .unwrap();
    drop(store);
    assert_eq!(user_version(&path), 2);

    let store = HistoryStore::open(&path).unwrap();
    let imports = store
        .search(&HistoryQuery {
            kinds: vec![EntryKind::Import],
            ..HistoryQuery::default()
        })
        .unwrap();
    assert_eq!(texts(&imports), ["-- Import a.csv into t · 1 rows"]);
    assert_eq!(store.count(None).unwrap(), 3);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn two_stores_upgrading_one_file_add_the_column_once() {
    let dir = temp_dir("version-1-race");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("history.sqlite");
    version_1_file(&path, ConnectionId::new());
    let stores: Vec<_> = (0..4)
        .map(|_| {
            let path = path.clone();
            thread::spawn(move || HistoryStore::open(&path))
        })
        .collect();
    for store in stores {
        let store = store.join().unwrap().unwrap();
        assert_eq!(store.count(None).unwrap(), 2);
    }
    assert_eq!(user_version(&path), 2);
    let columns: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row(
            "select count(*) from pragma_table_info('entries') where name = 'kind'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(columns, 1);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pages_follow_the_newest_first_order() {
    let dir = temp_dir("pages");
    let store = open(&dir);
    let connection = ConnectionId::new();
    // Three statements of one script share their start time, to the millisecond.
    let seconds = [5, 1, 3, 3, 3, 2, 4, 3];
    for (n, second) in seconds.iter().enumerate() {
        store
            .record(entry(connection, *second, &format!("select {n}")))
            .unwrap();
    }
    let mut pages = Vec::new();
    let mut query = HistoryQuery {
        limit: 3,
        ..HistoryQuery::default()
    };
    loop {
        let page = store.search(&query).unwrap();
        let Some(last) = page.last() else { break };
        query.after = Some(last.cursor());
        pages.push(
            texts(&page)
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(
        pages,
        [
            vec!["select 0", "select 6", "select 7"],
            vec!["select 4", "select 3", "select 2"],
            vec!["select 5", "select 1"],
        ]
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_statement_with_a_password_keeps_no_text() {
    let dir = temp_dir("password");
    let store = open(&dir);
    let sql = "alter role app password 'Tr0ub4dor&3'";
    let id = store
        .record(NewEntry {
            status: Status::Error,
            error: Some("42501: permission denied to alter role".to_owned()),
            ..entry(ConnectionId::new(), 1, sql)
        })
        .unwrap();
    let entries = store.search(&HistoryQuery::default()).unwrap();
    assert_eq!(entries[0].id, id);
    assert_eq!(entries[0].sql, None);
    assert_eq!(entries[0].omitted, Some(Omitted::Password));
    assert_eq!(entries[0].error, None);
    assert_eq!(entries[0].sql_bytes, sql.len() as u64);
    assert_eq!(entries[0].status, Status::Error);
    assert!(search(&store, "Tr0ub4dor").is_empty());
    assert!(!contains(&on_disk(&dir), "Tr0ub4dor"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_statement_over_256_kb_keeps_no_text() {
    let dir = temp_dir("too-long");
    let store = open(&dir);
    let connection = ConnectionId::new();
    let fits = format!("select '{}'", "x".repeat(MAX_SAVED_SQL_BYTES - 9));
    assert_eq!(fits.len(), MAX_SAVED_SQL_BYTES);
    let over = format!("{fits} ");
    store.record(entry(connection, 1, &fits)).unwrap();
    store
        .record(NewEntry {
            status: Status::Error,
            error: Some("54000: statement too complex".to_owned()),
            ..entry(connection, 2, &over)
        })
        .unwrap();
    let entries = store.search(&HistoryQuery::default()).unwrap();
    assert_eq!(entries[0].sql, None);
    assert_eq!(entries[0].omitted, Some(Omitted::TooLong));
    assert_eq!(entries[0].sql_bytes, MAX_SAVED_SQL_BYTES as u64 + 1);
    assert_eq!(
        entries[0].error.as_deref(),
        Some("54000: statement too complex")
    );
    assert_eq!(entries[1].sql.as_deref(), Some(fits.as_str()));
    assert_eq!(entries[1].omitted, None);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_error_keeps_its_first_line_up_to_500_characters() {
    let dir = temp_dir("error-line");
    let store = open(&dir);
    let connection = ConnectionId::new();
    let error = |second, text: String| {
        store
            .record(NewEntry {
                status: Status::Error,
                error: Some(text),
                ..entry(connection, second, "select x")
            })
            .unwrap();
    };
    error(
        1,
        "42703: column \"x\" does not exist\nLINE 1: select x\n               ^".to_owned(),
    );
    error(2, format!("HY000: {}", "ж".repeat(600)));
    let entries = store.search(&HistoryQuery::default()).unwrap();
    let long = entries[0].error.as_deref().unwrap();
    assert_eq!(long.chars().count(), 500);
    assert!(long.starts_with("HY000: жж"));
    assert_eq!(
        entries[1].error.as_deref(),
        Some("42703: column \"x\" does not exist")
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_deleted_entry_leaves_no_text_on_disk() {
    let dir = temp_dir("delete");
    let store = open(&dir);
    let connection = ConnectionId::new();
    let kept = store
        .record(entry(connection, 1, "select 'kept-marker'"))
        .unwrap();
    let short = store
        .record(entry(connection, 2, "select 'short-marker'"))
        .unwrap();
    // Longer than a page: the text spills into overflow pages.
    let long_sql = format!("select '{}'", "long-marker ".repeat(2_000));
    let long = store.record(entry(connection, 3, &long_sql)).unwrap();
    assert!(contains(&on_disk(&dir), "short-marker"));
    assert!(store.delete(short).unwrap());
    assert!(store.delete(long).unwrap());
    assert!(!store.delete(short).unwrap());
    assert_eq!(search(&store, "marker"), ["select 'kept-marker'"]);
    let bytes = on_disk(&dir);
    assert!(!contains(&bytes, "short-marker"));
    assert!(!contains(&bytes, "long-marker"));
    assert!(contains(&bytes, "kept-marker"));
    assert_eq!(store.search(&HistoryQuery::default()).unwrap()[0].id, kept);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn clear_removes_one_connection_or_all() {
    let dir = temp_dir("clear");
    let store = open(&dir);
    let (a, b) = (ConnectionId::new(), ConnectionId::new());
    for second in 0..5 {
        store
            .record(entry(a, second, &format!("select 'a-marker-{second}'")))
            .unwrap();
    }
    for second in 0..3 {
        store
            .record(entry(b, second, &format!("select 'b-marker-{second}'")))
            .unwrap();
    }
    assert_eq!(store.count(Some(a)).unwrap(), 5);
    assert_eq!(store.count(Some(b)).unwrap(), 3);
    assert_eq!(store.count(None).unwrap(), 8);
    assert_eq!(store.clear(Some(a)).unwrap(), 5);
    assert_eq!(store.count(Some(a)).unwrap(), 0);
    assert_eq!(store.count(None).unwrap(), 3);
    let bytes = on_disk(&dir);
    assert!(!contains(&bytes, "a-marker"));
    assert!(contains(&bytes, "b-marker"));
    assert_eq!(store.clear(None).unwrap(), 3);
    assert_eq!(store.count(None).unwrap(), 0);
    assert!(!contains(&on_disk(&dir), "b-marker"));
    assert_eq!(
        fs::metadata(dir.join("history.sqlite-wal")).unwrap().len(),
        0
    );
    store.record(entry(b, 9, "select 'after'")).unwrap();
    assert_eq!(search(&store, ""), ["select 'after'"]);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn connections_with_entries_take_their_latest_name() {
    let dir = temp_dir("connections");
    let store = open(&dir);
    let (a, b, gone) = (
        ConnectionId::new(),
        ConnectionId::new(),
        ConnectionId::new(),
    );
    let named = |id, second, name: &str, db_kind: DbKind| NewEntry {
        connection_name: name.to_owned(),
        db_kind: db_kind.into(),
        ..entry(id, second, "select 1")
    };
    store
        .record(named(gone, 1, "old shop", DbKind::MySql))
        .unwrap();
    store
        .record(named(a, 2, "local", DbKind::Postgres))
        .unwrap();
    store
        .record(named(a, 5, "local pg", DbKind::Postgres))
        .unwrap();
    // Recorded later, started earlier: the name of the newest start wins.
    store
        .record(named(a, 4, "local", DbKind::Postgres))
        .unwrap();
    store.record(named(b, 3, "notes", DbKind::Sqlite)).unwrap();
    assert_eq!(
        store.connections().unwrap(),
        [
            HistoryConnection {
                id: a,
                name: "local pg".to_owned(),
                db_kind: DbKind::Postgres.into(),
                entries: 3,
            },
            HistoryConnection {
                id: b,
                name: "notes".to_owned(),
                db_kind: DbKind::Sqlite.into(),
                entries: 1,
            },
            HistoryConnection {
                id: gone,
                name: "old shop".to_owned(),
                db_kind: DbKind::MySql.into(),
                entries: 1,
            },
        ]
    );
    fs::remove_dir_all(&dir).unwrap();
}

fn products() -> PointsRead {
    PointsRead {
        collection: "products".to_owned(),
        filter: Some(
            "{\"must\": [\n  {\"key\": \"country\", \"match\": {\"value\": \"VN\"}}\n]}".to_owned(),
        ),
        order: Some(PointOrder {
            key: "price".to_owned(),
            descending: true,
        }),
        similar: None,
        visualize: false,
    }
}

#[test]
fn a_read_of_points_is_kept_with_its_collection_filter_sort_and_search() {
    let dir = temp_dir("points");
    let store = open(&dir);
    let (vectors, shop) = (ConnectionId::new(), ConnectionId::new());
    let read = products();
    let similar = PointsRead {
        collection: "products".to_owned(),
        filter: None,
        order: None,
        similar: Some(Similar {
            to: PointId::Number(5),
            vector: None,
            limit: 20,
            exact: false,
        }),
        visualize: false,
    };
    for (second, read) in [(1, &read), (2, &similar)] {
        store
            .record(NewEntry {
                connection_name: "vectors-dev".to_owned(),
                db_kind: Database::Qdrant,
                row_count: Some(200),
                sql: read.text(),
                kind: EntryKind::Points,
                ..entry(vectors, second, "")
            })
            .unwrap();
    }
    store.record(entry(shop, 3, "select 1")).unwrap();

    let all = store.search(&HistoryQuery::default()).unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(
        (all[2].kind, all[2].db_kind, all[2].row_count),
        (EntryKind::Points, Database::Qdrant, Some(200))
    );
    assert_eq!(
        PointsRead::parse(all[2].sql.as_deref().unwrap()),
        Some(read)
    );
    assert_eq!(
        PointsRead::parse(all[1].sql.as_deref().unwrap()),
        Some(similar)
    );
    assert_eq!(PointsRead::parse("select 1"), None);

    let points = store
        .search(&HistoryQuery {
            kinds: vec![EntryKind::Points],
            ..HistoryQuery::default()
        })
        .unwrap();
    assert_eq!(points.len(), 2);
    assert_eq!(
        search(&store, "\"country\"").len(),
        1,
        "the filter as typed"
    );
    assert_eq!(search(&store, "products").len(), 2);
    assert_eq!(
        store.connections().unwrap(),
        [
            HistoryConnection {
                id: shop,
                name: "local".to_owned(),
                db_kind: DbKind::Postgres.into(),
                entries: 1,
            },
            HistoryConnection {
                id: vectors,
                name: "vectors-dev".to_owned(),
                db_kind: Database::Qdrant,
                entries: 2,
            },
        ]
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_read_of_points_comes_back_from_its_text_as_it_was() {
    let odd = PointsRead {
        collection: "žlutý kůň \"#1\"\n50%".to_owned(),
        filter: Some("{\"should\": []}\n\n".to_owned()),
        order: None,
        similar: Some(Similar {
            to: PointId::Uuid("8d6d3f0a-1b2c-4d5e-8f90-a1b2c3d4e5f6".to_owned()),
            vector: Some("image".to_owned()),
            limit: 1_000,
            exact: true,
        }),
        visualize: false,
    };
    let text = odd.text();
    let (head, filter) = text.split_once('\n').unwrap();
    assert!(head.contains(r##""žlutý kůň \"#1\"\n50%""##), "{head}");
    assert_eq!(filter, "{\"should\": []}\n\n");
    assert_eq!(PointsRead::parse(&text), Some(odd));

    let bare = PointsRead {
        collection: "products".to_owned(),
        filter: None,
        order: None,
        similar: None,
        visualize: false,
    };
    assert_eq!(bare.text(), r#"{"collection":"products"}"#);
    assert_eq!(PointsRead::parse(&bare.text()), Some(bare.clone()));
    assert_eq!(
        PointsRead::parse(r#"{"collection":"products","later":{"x":1}}"#),
        Some(bare),
        "a later querydo may add names"
    );
    for junk in [
        "",
        "{}",
        r#"{"collection":1}"#,
        r#"{"collection":"a","sort":{"key":"price"}}"#,
        r#"{"collection":"a","similar":{"to":-1,"vector":null,"limit":20,"exact":false}}"#,
        r#"{"collection":"a","similar":{"to":"not an id","vector":null,"limit":20,"exact":false}}"#,
        r#"{"collection":"a","visualize":"map"}"#,
        "-- Import a.csv into t · 3 rows",
    ] {
        assert_eq!(PointsRead::parse(junk), None, "{junk}");
    }
}

/// Only a Run of Visualize says so.
#[test]
fn a_run_of_visualize_is_told_from_a_list_with_the_same_filter() {
    let list = PointsRead {
        order: None,
        ..products()
    };
    let map = PointsRead {
        visualize: true,
        ..list.clone()
    };
    assert_eq!(
        map.text().lines().next(),
        Some(r#"{"collection":"products","visualize":true}"#)
    );
    assert_eq!(
        list.text().lines().next(),
        Some(r#"{"collection":"products"}"#)
    );
    assert_eq!(PointsRead::parse(&map.text()), Some(map));
    assert_eq!(PointsRead::parse(&list.text()), Some(list));
}

/// Once, a kind that only a later querydo writes kept all the connections from being listed.
#[test]
fn connections_leave_out_entries_this_querydo_does_not_know() {
    let dir = temp_dir("later-connections");
    let store = open(&dir);
    let (both, later_only, other_database) = (
        ConnectionId::new(),
        ConnectionId::new(),
        ConnectionId::new(),
    );
    store.record(entry(both, 1, "select 1")).unwrap();
    drop(store);
    let file = rusqlite::Connection::open(dir.join("history.sqlite")).unwrap();
    for (id, name, db_kind, kind, second) in [
        (both, "renamed later", "postgres", "later", 5),
        (later_only, "later", "postgres", "later", 2),
        (other_database, "milvus", "milvus", "statement", 3),
    ] {
        file.execute(
            "insert into entries (connection_id, connection_name, db_kind, started_at, \
             duration_ms, status, sql, sql_bytes, kind) \
             values (?1, ?2, ?3, ?4, 1, 'ok', 'select 2', 8, ?5)",
            rusqlite::params![
                id.to_string(),
                name,
                db_kind,
                at(second).duration_since(UNIX_EPOCH).unwrap().as_millis() as i64,
                kind
            ],
        )
        .unwrap();
    }
    drop(file);

    let store = open(&dir);
    assert_eq!(
        store.connections().unwrap(),
        [HistoryConnection {
            id: both,
            name: "local".to_owned(),
            db_kind: DbKind::Postgres.into(),
            entries: 1,
        }]
    );
    assert_eq!(
        texts(&store.search(&HistoryQuery::default()).unwrap()),
        ["select 1"]
    );
    assert_eq!(
        store.count(None).unwrap(),
        4,
        "kept on disk for the later querydo"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_newer_or_foreign_file_is_refused_and_kept() {
    let dir = temp_dir("refused");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("history.sqlite");

    let newer = rusqlite::Connection::open(&path).unwrap();
    newer
        .execute_batch("create table entries (id integer primary key); pragma user_version = 3;")
        .unwrap();
    drop(newer);
    let before = fs::read(&path).unwrap();
    let error = HistoryStore::open(&path).err().unwrap();
    assert!(
        matches!(error, StoreError::NewerHistory { found: 3, .. }),
        "{error}"
    );
    assert!(error.to_string().contains("this one reads version 2"));
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(!dir.join("history.sqlite-wal").exists());

    fs::remove_file(&path).unwrap();
    let foreign = rusqlite::Connection::open(&path).unwrap();
    foreign
        .execute_batch("create table notes (body text);")
        .unwrap();
    drop(foreign);
    let before = fs::read(&path).unwrap();
    let error = HistoryStore::open(&path).err().unwrap();
    assert!(matches!(error, StoreError::History { .. }), "{error}");
    assert!(error.to_string().contains("not a querydo history"));
    assert_eq!(fs::read(&path).unwrap(), before);

    fs::write(
        &path,
        "select 'not a database at all, but long enough to be read'",
    )
    .unwrap();
    let before = fs::read(&path).unwrap();
    let error = HistoryStore::open(&path).err().unwrap();
    assert!(matches!(error, StoreError::History { .. }), "{error}");
    assert!(!error.to_string().contains("not a database at all"));
    assert_eq!(fs::read(&path).unwrap(), before);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn errors_do_not_quote_the_statement() {
    let dir = temp_dir("quiet-errors");
    let store = open(&dir);
    let other = rusqlite::Connection::open(dir.join("history.sqlite")).unwrap();
    other.execute_batch("drop table entries;").unwrap();
    let error = store
        .record(entry(ConnectionId::new(), 1, "select 'quiet-marker'"))
        .err()
        .unwrap();
    assert!(matches!(error, StoreError::History { .. }), "{error}");
    assert!(error.to_string().contains("entries"), "{error}");
    assert!(!error.to_string().contains("quiet-marker"), "{error}");
    let error = store.search(&HistoryQuery {
        text: "quiet-marker".to_owned(),
        ..HistoryQuery::default()
    });
    assert!(!error.err().unwrap().to_string().contains("quiet-marker"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn many_threads_and_a_second_store_write_at_once() {
    let dir = temp_dir("threads");
    let path = dir.join("history.sqlite");
    let store = Arc::new(open(&dir));
    let mut handles = Vec::new();
    for thread in 0..8 {
        let store = Arc::clone(&store);
        handles.push(thread::spawn(move || {
            let connection = ConnectionId::new();
            for n in 0..100 {
                store
                    .record(entry(connection, n, &format!("select {thread}, {n}")))
                    .unwrap();
            }
        }));
    }
    let second = thread::spawn(move || {
        let store = HistoryStore::open(&path).unwrap();
        for n in 0..100 {
            store
                .record(entry(ConnectionId::new(), n, "select 'second'"))
                .unwrap();
            store.search(&HistoryQuery::default()).unwrap();
        }
    });
    for handle in handles {
        handle.join().unwrap();
    }
    second.join().unwrap();
    assert_eq!(store.count(None).unwrap(), 900);
    assert_eq!(store.connections().unwrap().len(), 108);
    fs::remove_dir_all(&dir).unwrap();
}

/// A small deterministic generator, so every run measures the same text.
struct Words(u64);

impl Words {
    fn next(&mut self, below: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % below
    }
}

const TABLES: [&str; 8] = [
    "orders",
    "order_items",
    "customers",
    "products",
    "invoices",
    "payments",
    "shipments",
    "audit_log",
];

/// 60% `SELECT`, 30% `UPDATE`, 10% `INSERT` of 20–300 rows, as a day's work has them.
fn statement(words: &mut Words, n: u64) -> String {
    let table = TABLES[words.next(TABLES.len() as u64) as usize];
    match words.next(10) {
        0..6 => format!(
            "select id, status, total, created_at from {table} where customer_id = {} \
             and created_at > now() - interval '{} days' order by created_at desc limit 50",
            words.next(100_000),
            words.next(90) + 1,
        ),
        6..9 => format!("update {table} set status = 'shipped', updated_at = now() where id = {n}"),
        _ => {
            let rows = 20 + words.next(255);
            let mut sql = format!("insert into {table} (id, quantity, price) values ");
            for row in 0..rows {
                if row > 0 {
                    sql.push_str(", ");
                }
                sql.push_str(&format!(
                    "({}, {}, {}.{:02})",
                    words.next(100_000),
                    words.next(20) + 1,
                    words.next(1_000),
                    words.next(100),
                ));
            }
            sql
        }
    }
}

fn millis(duration: Duration) -> String {
    format!("{:.1} ms", duration.as_secs_f64() * 1_000.0)
}

/// `cargo test -p qd-store --release --test history -- --ignored --nocapture time_`
#[test]
#[ignore = "timing, run by hand in release"]
fn time_with_100_000_entries() {
    let dir = temp_dir("timing");
    let store = open(&dir);
    let connections: Vec<ConnectionId> = (0..5).map(|_| ConnectionId::new()).collect();
    let mut words = Words(0x9e37_79b9_7f4a_7c15);
    let mut text = 0;
    let mut slowest = Duration::ZERO;
    let started = Instant::now();
    for n in 0..100_000 {
        let mut sql = statement(&mut words, n);
        if n == 1_000 {
            sql.push_str(" -- needle-only-once");
        }
        text += sql.len();
        let mut new = entry(connections[(n % 5) as usize], n, &sql);
        new.started_at += Duration::from_millis(n % 1_000);
        let one = Instant::now();
        store.record(new).unwrap();
        slowest = slowest.max(one.elapsed());
    }
    let total = started.elapsed();
    eprintln!(
        "recorded 100,000 entries, {:.1} MB of text, in {:.2} s: {} each, slowest {}",
        text as f64 / 1e6,
        total.as_secs_f64(),
        millis(total / 100_000),
        millis(slowest),
    );
    let size = fs::metadata(dir.join("history.sqlite")).unwrap().len();
    eprintln!("file: {:.1} MB", size as f64 / 1e6);

    let time = |label: &str, query: HistoryQuery| {
        let mut runs = Vec::new();
        let mut found = 0;
        for _ in 0..5 {
            let one = Instant::now();
            found = store.search(&query).unwrap().len();
            runs.push(one.elapsed());
        }
        runs.sort();
        eprintln!(
            "{label}: {found} found, {} to {}",
            millis(runs[0]),
            millis(runs[4])
        );
    };
    time("no text", HistoryQuery::default());
    for text in [
        "shipped",
        "customer_id = 4",
        "(4242, 7, ",
        "needle-only-once",
        "no such text",
    ] {
        time(
            &format!("`{text}`"),
            HistoryQuery {
                text: text.to_owned(),
                ..HistoryQuery::default()
            },
        );
    }
    time(
        "`no such text`, one connection",
        HistoryQuery {
            text: "no such text".to_owned(),
            connection: Some(connections[0]),
            ..HistoryQuery::default()
        },
    );

    let mut prunes = Vec::new();
    for n in 100_000..102_000 {
        let one = Instant::now();
        let id = store
            .record(entry(connections[0], n, "select 'pruning'"))
            .unwrap();
        let took = one.elapsed();
        if store.count(None).unwrap() <= 100_000 && prunes.len() < 2 {
            prunes.push((id, took));
        }
    }
    eprintln!("record that prunes 1,000 entries: {prunes:?}");
    assert_eq!(store.count(None).unwrap(), 100_000);

    let one = Instant::now();
    let last = store.search(&HistoryQuery::default()).unwrap()[0].id;
    store.delete(last).unwrap();
    eprintln!("delete one: {}", millis(one.elapsed()));
    let one = Instant::now();
    let cleared = store.clear(Some(connections[1])).unwrap();
    eprintln!("clear {cleared} entries: {}", millis(one.elapsed()));
    let one = Instant::now();
    let cleared = store.clear(None).unwrap();
    eprintln!("clear all {cleared} entries: {}", millis(one.elapsed()));
    fs::remove_dir_all(&dir).unwrap();
}

fn orders(asked: DocumentsAsked) -> DocumentsRead {
    DocumentsRead {
        name: CollectionName::new("shop", "orders"),
        asked,
    }
}

fn by(path: &[&str], descending: bool) -> DocumentOrder {
    DocumentOrder {
        path: path.iter().map(|name| (*name).to_owned()).collect(),
        descending,
    }
}

#[test]
fn a_read_of_documents_is_its_own_kind_and_found_by_its_words() {
    let dir = temp_dir("documents");
    let store = open(&dir);
    let connection = ConnectionId::new();
    let filtered = orders(DocumentsAsked::Filter {
        filter: Some("{ status: 'paid' }".into()),
        order: vec![by(&["total"], true)],
    });
    let read = NewEntry {
        db_kind: Database::MongoDb,
        kind: EntryKind::Documents,
        ..entry(connection, 2, &filtered.text())
    };
    store.record(entry(connection, 1, "select 1")).unwrap();
    store.record(read).unwrap();
    let found = |text: &str| {
        let query = HistoryQuery {
            text: text.into(),
            kinds: vec![EntryKind::Documents],
            ..HistoryQuery::default()
        };
        store.search(&query).unwrap()
    };
    for text in ["", "orders", "'paid'"] {
        let entries = found(text);
        assert_eq!(entries.len(), 1, "{text}");
        assert_eq!(entries[0].kind, EntryKind::Documents);
        assert_eq!(entries[0].db_kind, Database::MongoDb);
        assert_eq!(
            DocumentsRead::parse(entries[0].sql.as_deref().unwrap()).as_ref(),
            Some(&filtered)
        );
    }
    assert!(found("select").is_empty());

    let points = NewEntry {
        db_kind: Database::Qdrant,
        kind: EntryKind::Points,
        ..entry(connection, 3, "{\"collection\":\"products\"}")
    };
    store.record(points).unwrap();
    let mut both = HistoryQuery {
        kinds: vec![EntryKind::Points, EntryKind::Documents],
        ..HistoryQuery::default()
    };
    let kinds = |query: &HistoryQuery| -> Vec<EntryKind> {
        let entries = store.search(query).unwrap();
        entries.iter().map(|entry| entry.kind).collect()
    };
    assert_eq!(kinds(&both), [EntryKind::Points, EntryKind::Documents]);
    both.limit = 1;
    both.after = Some(store.search(&both).unwrap()[0].cursor());
    assert_eq!(kinds(&both), [EntryKind::Documents]);
}

#[test]
fn a_command_that_changed_documents_is_its_own_kind_and_found_by_its_words() {
    let dir = temp_dir("documents-write");
    let store = open(&dir);
    let connection = ConnectionId::new();
    let command =
        "db.orders.updateOne(\n  {_id: 7, status: 'paid'},\n  {$set: {status: 'sent'}}\n)";
    let write = DocumentsWrite {
        name: CollectionName::new("shop", "orders"),
        command: command.into(),
        bulk: None,
        index: None,
        whole: false,
    };
    assert_eq!(
        head_and_rest(&write.text()),
        (
            json!({"collection": "orders", "database": "shop"}),
            command.to_owned()
        )
    );
    let read = orders(DocumentsAsked::Filter {
        filter: Some("{status: 'paid'}".into()),
        order: Vec::new(),
    });
    let of = |secs, kind, text: &str, script_run| NewEntry {
        db_kind: Database::MongoDb,
        kind,
        script_run,
        ..entry(connection, secs, text)
    };
    store
        .record(of(1, EntryKind::Documents, &read.text(), None))
        .unwrap();
    for secs in [2, 3] {
        let saved = of(secs, EntryKind::DocumentsWrite, &write.text(), Some(9));
        store.record(saved).unwrap();
    }
    let found = |text: &str, kinds: &[EntryKind]| {
        let query = HistoryQuery {
            text: text.into(),
            kinds: kinds.to_vec(),
            ..HistoryQuery::default()
        };
        store.search(&query).unwrap()
    };
    let writes = found("", &[EntryKind::DocumentsWrite]);
    assert_eq!(writes.len(), 2);
    for saved in &writes {
        assert_eq!(saved.kind, EntryKind::DocumentsWrite);
        assert_eq!(saved.script_run, Some(9));
        let text = saved.sql.as_deref().unwrap();
        assert_eq!(DocumentsWrite::parse(text).as_ref(), Some(&write));
    }
    assert_eq!(found("$set", &[]), writes);
    assert_eq!(found("'paid'", &[]).len(), 3);
    assert_eq!(found("", &[EntryKind::Documents]).len(), 1);

    let secret = DocumentsWrite {
        command: "db.users.updateOne({_id: 1}, {$set: {passwordHash: 'x9'}})".into(),
        ..write.clone()
    };
    let saved = NewEntry {
        error: Some("121: refuse passwordHash: 'x9'".into()),
        ..of(4, EntryKind::DocumentsWrite, &secret.text(), None)
    };
    store.record(saved).unwrap();
    let kept = &found("", &[EntryKind::DocumentsWrite])[0];
    assert_eq!((&kept.sql, &kept.error), (&None, &None));
    assert_eq!(kept.omitted, Some(Omitted::Password));

    let later = "{\"collection\":\"orders\",\"database\":\"shop\",\"later\":1}\ndb";
    assert_eq!(DocumentsWrite::parse(later).unwrap().command, "db");
    for junk in [
        "",
        "update orders set a = 1",
        r#"{"collection":"orders","database":"shop"}"#,
        "{\"collection\":\"orders\"}\ndb",
        "{\"collection\":1,\"database\":\"shop\"}\ndb",
        "[]\ndb",
    ] {
        assert_eq!(DocumentsWrite::parse(junk), None, "{junk}");
    }
}

#[test]
fn a_run_over_many_documents_says_what_it_was_to_do() {
    let command = "db.orders.deleteMany({status: 'open'})";
    let run = |deletes| DocumentsWrite {
        name: CollectionName::new("shop", "orders"),
        command: command.into(),
        bulk: Some(BulkWrite {
            deletes,
            of: 428_572,
        }),
        index: None,
        whole: false,
    };
    for (deletes, work) in [(false, "update"), (true, "delete")] {
        let write = run(deletes);
        assert_eq!(
            head_and_rest(&write.text()),
            (
                json!({
                    "bulk": {"of": 428_572, "work": work},
                    "collection": "orders",
                    "database": "shop",
                }),
                command.to_owned()
            )
        );
        assert_eq!(DocumentsWrite::parse(&write.text()), Some(write));
    }
    // Of a later querydo: the command is still worth showing.
    for bulk in [
        r#"{"of":3,"work":"replace"}"#,
        r#"{"of":-1,"work":"update"}"#,
        r#"{"work":"update"}"#,
        "true",
    ] {
        let text =
            format!("{{\"bulk\":{bulk},\"collection\":\"orders\",\"database\":\"shop\"}}\ndb");
        let write = DocumentsWrite::parse(&text).unwrap();
        assert_eq!((write.command.as_str(), write.bulk), ("db", None), "{bulk}");
    }
}

#[test]
fn a_command_on_the_collection_itself_says_so() {
    let write = |command: &str, whole| DocumentsWrite {
        name: CollectionName::new("shop", "orders"),
        command: command.into(),
        bulk: None,
        index: None,
        whole,
    };
    for command in ["db.createCollection('orders')", "db.orders.drop()"] {
        let dropped = write(command, true);
        assert_eq!(
            head_and_rest(&dropped.text()),
            (
                json!({ "collection": "orders", "database": "shop", "whole": true }),
                command.to_owned()
            )
        );
        assert_eq!(DocumentsWrite::parse(&dropped.text()), Some(dropped));
    }
    for whole in ["false", "1", "{}", "null"] {
        let text =
            format!("{{\"collection\":\"orders\",\"database\":\"shop\",\"whole\":{whole}}}\ndb");
        assert_eq!(DocumentsWrite::parse(&text), Some(write("db", false)));
    }
}

#[test]
fn a_command_on_an_index_says_whether_the_server_went_on() {
    let command = "db.orders.createIndex({status: 1}, {name: 'status_1'})";
    for goes_on in [false, true] {
        let write = DocumentsWrite {
            name: CollectionName::new("shop", "orders"),
            command: command.into(),
            bulk: None,
            index: Some(IndexWrite { goes_on }),
            whole: false,
        };
        assert_eq!(
            head_and_rest(&write.text()),
            (
                json!({
                    "collection": "orders",
                    "database": "shop",
                    "index": {"goes_on": goes_on},
                }),
                command.to_owned()
            )
        );
        assert_eq!(DocumentsWrite::parse(&write.text()), Some(write));
    }
    for index in [r#"{"goes_on":1}"#, "{}", "true", "null"] {
        let text =
            format!("{{\"collection\":\"orders\",\"database\":\"shop\",\"index\":{index}}}\ndb");
        let write = DocumentsWrite::parse(&text).unwrap();
        assert_eq!(
            (write.command.as_str(), write.index),
            ("db", None),
            "{index}"
        );
    }
}

#[test]
fn a_read_of_documents_comes_back_from_its_text_as_it_was() {
    let typed = "{\n  status: 'paid', // \u{111}\u{1a1}n\n}";
    let filter = orders(DocumentsAsked::Filter {
        filter: Some(typed.into()),
        order: vec![by(&["address", "city.name"], false), by(&["_id"], true)],
    });
    let sort = json!([
        {"key": ["address", "city.name"], "descending": false},
        {"key": ["_id"], "descending": true},
    ]);
    assert_eq!(
        head_and_rest(&filter.text()),
        (
            json!({"collection": "orders", "database": "shop", "sort": sort}),
            typed.to_owned()
        )
    );
    let stages = "[\n  { $match: {} },\n  { $limit: 5 },\n]";
    let pipeline = |up_to| {
        orders(DocumentsAsked::Pipeline {
            stages: stages.into(),
            up_to,
        })
    };
    let up_to_one =
        json!({"collection": "orders", "database": "shop", "pipeline": true, "up_to": 1});
    assert_eq!(
        head_and_rest(&pipeline(Some(1)).text()),
        (up_to_one, stages.to_owned())
    );
    let plain = orders(DocumentsAsked::Filter {
        filter: None,
        order: Vec::new(),
    });
    for read in [&filter, &pipeline(None), &pipeline(Some(0)), &plain] {
        assert_eq!(DocumentsRead::parse(&read.text()).as_ref(), Some(read));
        assert_eq!(read.is_plain(), read == &plain);
    }
    let later = r#"{"collection":"orders","database":"shop","later":{"x":1}}"#;
    assert_eq!(DocumentsRead::parse(later), Some(plain));
    for junk in [
        "select 1",
        "",
        "[]",
        r#"{"collection":"orders"}"#,
        r#"{"database":"shop"}"#,
        r#"{"database":"shop","collection":"orders","pipeline":true}"#,
        "{\"database\":\"shop\",\"collection\":\"orders\",\"pipeline\":1}\n[]",
        "{\"database\":\"shop\",\"collection\":\"orders\",\"pipeline\":true,\"up_to\":-1}\n[]",
        r#"{"database":"shop","collection":"orders","sort":"total"}"#,
        r#"{"database":"shop","collection":"orders","sort":[{"key":[],"descending":true}]}"#,
        r#"{"database":"shop","collection":"orders","sort":[{"key":["a"]}]}"#,
    ] {
        assert_eq!(DocumentsRead::parse(junk), None, "{junk}");
    }
}
