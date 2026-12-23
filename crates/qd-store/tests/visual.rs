//! The canvases of the Visual tab, one file per connection.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use qd_sql::visual::{
    ColumnRef, Condition, Field, FieldValue, Group, Grouping, Join, JoinKind, Op, Operand, Query,
    Sort, Source, SourceBody, SourceColumn, SourceId, Table, Test,
};
use qd_store::{
    BoxPlace, Canvas, Canvases, ConnectionId, StoreError, VISUAL_VERSION, View, VisualStore,
};
use serde_json::{Value, json};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("qd-visual-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn col(source: u32, column: &str) -> ColumnRef {
    ColumnRef {
        source: SourceId(source),
        column: column.to_owned(),
    }
}

fn table(name: &str, columns: &[(&str, &str)]) -> Table {
    Table {
        namespace: "public".into(),
        name: name.into(),
        columns: columns
            .iter()
            .map(|(name, type_name)| SourceColumn {
                name: (*name).into(),
                type_name: (*type_name).into(),
            })
            .collect(),
        unique_keys: vec![vec!["id".into()]],
        missing: false,
    }
}

fn field(value: FieldValue) -> Field {
    Field {
        value,
        name: String::new(),
        show: true,
        sort: None,
        group: Grouping::None,
        filter: None,
    }
}

fn column(source: u32, name: &str) -> Field {
    field(FieldValue::Column(col(source, name)))
}

/// Every part of the model: four join kinds, every condition and test, every grouping, a
/// subquery in `from` and a Has rows in.
fn full_query() -> Query {
    let orders = table(
        "orders",
        &[
            ("id", "integer"),
            ("customer_id", "integer"),
            ("status", "text"),
            ("created_at", "timestamp without time zone"),
            ("unused", "text"),
        ],
    );
    let customers = table(
        "customers",
        &[("id", "integer"), ("country", "text"), ("note", "text")],
    );
    let payments = table(
        "payments",
        &[
            ("order_id", "integer"),
            ("amount", "numeric"),
            ("x", "text"),
        ],
    );
    let inner = Query {
        sources: vec![Source {
            id: SourceId(5),
            alias: "pa".into(),
            body: SourceBody::Table(payments.clone()),
        }],
        fields: vec![
            Field {
                group: Grouping::GroupBy,
                ..column(5, "order_id")
            },
            Field {
                name: "paid".into(),
                group: Grouping::Sum,
                ..column(5, "amount")
            },
        ],
        distinct: false,
        limit: Some(10),
        offset: Some(20),
        ..Query::default()
    };
    let has_rows = Query {
        sources: vec![Source {
            id: SourceId(6),
            alias: "pb".into(),
            body: SourceBody::Table(payments),
        }],
        filter: Group::all(vec![Condition::Test {
            column: col(6, "order_id"),
            test: Test::Compare {
                op: Op::Eq,
                right: Operand::Column(col(1, "id")),
            },
        }]),
        ..Query::default()
    };
    let compare = |op, text: &str| Test::Compare {
        op,
        right: Operand::Value(text.into()),
    };
    let mut fields = vec![
        Field {
            sort: Some(Sort {
                descending: true,
                rank: 2,
            }),
            name: "Číslo kávy".into(),
            ..column(1, "id")
        },
        Field {
            show: false,
            filter: Some(Test::Between {
                low: Operand::Value("2026-01-01".into()),
                high: Operand::Column(col(4, "x")),
            }),
            ..column(1, "created_at")
        },
        Field {
            name: "revenue".into(),
            group: Grouping::Sum,
            ..field(FieldValue::Expression("o.id * 2 -- note\n+ 1".into()))
        },
    ];
    for group in [
        Grouping::GroupBy,
        Grouping::Day,
        Grouping::Month,
        Grouping::Year,
        Grouping::Count,
        Grouping::CountDistinct,
        Grouping::CountIf(compare(Op::NotDistinct, "it's")),
        Grouping::Avg,
        Grouping::Min,
        Grouping::Max,
        Grouping::List,
    ] {
        fields.push(Field {
            group,
            ..column(2, "country")
        });
    }
    Query {
        sources: vec![
            Source {
                id: SourceId(1),
                alias: "o".into(),
                body: SourceBody::Table(orders),
            },
            Source {
                id: SourceId(2),
                alias: "c".into(),
                body: SourceBody::Table(customers.clone()),
            },
            Source {
                id: SourceId(3),
                alias: "c2".into(),
                body: SourceBody::Table(customers),
            },
            Source {
                id: SourceId(4),
                alias: "s".into(),
                body: SourceBody::Subquery(Box::new(inner)),
            },
        ],
        joins: vec![
            Join {
                source: SourceId(2),
                kind: JoinKind::Left,
                on: Group::all(vec![Condition::Test {
                    column: col(2, "id"),
                    test: Test::Compare {
                        op: Op::Eq,
                        right: Operand::Column(col(1, "customer_id")),
                    },
                }]),
            },
            Join {
                source: SourceId(3),
                kind: JoinKind::Full,
                on: Group::any(vec![
                    Condition::Test {
                        column: col(3, "id"),
                        test: compare(Op::Ge, "1"),
                    },
                    Condition::Custom("c2.id < 0".into()),
                ]),
            },
            Join {
                source: SourceId(4),
                kind: JoinKind::Right,
                on: Group::all(vec![Condition::Test {
                    column: col(4, "order_id"),
                    test: Test::Compare {
                        op: Op::Eq,
                        right: Operand::Column(col(1, "id")),
                    },
                }]),
            },
        ],
        fields,
        filter: Group::all(vec![
            Condition::Test {
                column: col(1, "status"),
                test: Test::In {
                    values: vec!["new".into(), "Doručené".into(), "a\\b".into()],
                    negated: true,
                },
            },
            Condition::Test {
                column: col(2, "country"),
                test: Test::Null { negated: false },
            },
            Condition::Exists {
                negated: true,
                query: Box::new(has_rows),
            },
            Condition::Group(Group::any(vec![
                Condition::Test {
                    column: col(1, "status"),
                    test: compare(Op::Like, "%x%"),
                },
                Condition::Test {
                    column: col(1, "id"),
                    test: compare(Op::Ne, "3"),
                },
                Condition::Test {
                    column: col(1, "id"),
                    test: compare(Op::Lt, "3"),
                },
                Condition::Test {
                    column: col(1, "id"),
                    test: compare(Op::Le, "3"),
                },
                Condition::Test {
                    column: col(1, "id"),
                    test: compare(Op::Gt, "3"),
                },
            ])),
        ]),
        distinct: true,
        limit: Some(50),
        offset: Some(100),
    }
}

/// What a canvas reads back as: tables hold the columns in use, and no keys until `drift`.
fn as_saved(mut query: Query) -> Query {
    let mut used: Vec<(u32, &str)> = vec![
        (1, "id"),
        (1, "customer_id"),
        (1, "status"),
        (1, "created_at"),
        (2, "id"),
        (2, "country"),
        (3, "id"),
        (5, "order_id"),
        (5, "amount"),
        (6, "order_id"),
    ];
    used.sort();
    query.each_query_mut(&mut |query: &mut Query| {
        for source in &mut query.sources {
            let id = source.id.0;
            if let SourceBody::Table(table) = &mut source.body {
                table
                    .columns
                    .retain(|column| used.contains(&(id, column.name.as_str())));
                table.unique_keys.clear();
            }
        }
    });
    query
}

fn place(x: f32, y: f32, height: Option<f32>) -> BoxPlace {
    BoxPlace { x, y, height }
}

fn full_canvas() -> Canvas {
    let mut canvas = Canvas::new("public", "orders", full_query());
    let layout = &mut canvas.view.layout;
    layout.boxes = BTreeMap::from([
        (SourceId(1), place(40.0, 120.5, None)),
        (SourceId(2), place(320.0, -60.25, Some(420.0))),
    ]);
    layout.result = [40.0, 420.0];
    layout.filter = [520.0, 420.0];
    layout.zoom = 0.75;
    layout.scroll = [12.0, -8.5];
    let mut child = View::default();
    child.layout.boxes = BTreeMap::from([(SourceId(5), place(1.0, 2.0, Some(3.0)))]);
    canvas.view.children = BTreeMap::from([(SourceId(4), child)]);
    canvas
}

#[test]
fn a_canvas_reads_back_as_it_was_saved() {
    let dir = temp_dir("round-trip");
    let store = VisualStore::open(&dir).unwrap();
    let connection = ConnectionId::new();
    assert_eq!(store.load(connection).unwrap(), Canvases::default());
    let mut canvases = Canvases::default();
    canvases.set(full_canvas());
    canvases.set(Canvas::new(
        "sales",
        "orders",
        Query::of_table(SourceId(1), "o", table("orders", &[("id", "integer")])),
    ));
    store.save(connection, &canvases).unwrap();
    let loaded = store.load(connection).unwrap();
    assert_eq!(loaded.canvases.len(), 2);
    let first = loaded.get("public", "orders").unwrap();
    assert_eq!(first.query, as_saved(full_query()));
    assert_eq!(first.view, full_canvas().view);
    let second = loaded.get("sales", "orders").unwrap();
    let SourceBody::Table(saved) = &second.query.sources[0].body else {
        unreachable!()
    };
    assert!(saved.columns.is_empty(), "no column in use");
    assert_eq!(loaded.unread(), 0);
    store.save(connection, &loaded).unwrap();
    assert_eq!(store.load(connection).unwrap(), loaded);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_file_is_plain_json_of_version_one() {
    let dir = temp_dir("format");
    let store = VisualStore::open(&dir).unwrap();
    let connection = ConnectionId::new();
    let mut canvases = Canvases::default();
    canvases.set(full_canvas());
    store.save(connection, &canvases).unwrap();
    let path = dir.join(format!("{connection}.json"));
    assert_eq!(store.path(connection), path);
    let file: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(file["version"], json!(VISUAL_VERSION));
    let canvas = &file["canvases"][0];
    assert_eq!(canvas["namespace"], json!("public"));
    assert_eq!(canvas["table"], json!("orders"));
    assert_eq!(canvas["layout"]["boxes"]["1"], json!([40.0, 120.5]));
    assert_eq!(
        canvas["layout"]["boxes"]["2"],
        json!([320.0, -60.25, 420.0])
    );
    assert_eq!(canvas["layout"]["zoom"], json!(0.75));
    assert_eq!(
        canvas["children"]["4"]["layout"]["boxes"]["5"],
        json!([1.0, 2.0, 3.0])
    );
    let source = &canvas["query"]["sources"][0];
    assert_eq!(source["id"], json!(1));
    assert_eq!(source["alias"], json!("o"));
    assert_eq!(
        source["table"]["columns"],
        json!([
            {"name": "id", "type": "integer"},
            {"name": "customer_id", "type": "integer"},
            {"name": "status", "type": "text"},
            {"name": "created_at", "type": "timestamp without time zone"},
        ])
    );
    assert!(source["table"].get("unique_keys").is_none());
    assert_eq!(
        canvas["query"]["fields"][0],
        json!({
            "column": {"source": 1, "column": "id"},
            "name": "Číslo kávy",
            "show": true,
            "sort": {"descending": true, "rank": 2},
            "group": "none",
        })
    );
    assert_eq!(
        canvas["query"]["joins"][0]["on"]["items"][0],
        json!({"test": {
            "column": {"source": 2, "column": "id"},
            "test": {"compare": {"op": "eq", "right": {"column": {"source": 1, "column": "customer_id"}}}},
        }})
    );
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.ends_with("}\n"));
    assert!(!text.contains("password"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unknown_keys_and_unread_canvases_are_kept() {
    let dir = temp_dir("unknown");
    fs::create_dir_all(&dir).unwrap();
    let connection = ConnectionId::new();
    let path = dir.join(format!("{connection}.json"));
    let later = json!({
        "namespace": "public",
        "table": "later",
        "query": {"sources": [{"id": 1, "alias": "l", "table": {"namespace": "public", "name": "later"}}],
                  "fields": [{"column": {"source": 1, "column": "id"}, "show": true, "group": "median"}]},
    });
    let extra_key = json!({
        "namespace": "public",
        "table": "extra",
        "query": {"sources": [{"id": 1, "alias": "e", "table": {"namespace": "public", "name": "extra"}, "lateral": true}]},
    });
    let file = json!({
        "version": 1,
        "theme": {"kept": true},
        "canvases": [
            {
                "namespace": "public",
                "table": "orders",
                "pinned": [1, 2],
                "layout": {"boxes": {"1": [0, 0]}, "grid": 8},
                "query": {"sources": [{"id": 1, "alias": "o", "table": {"namespace": "public", "name": "orders"}}]},
            },
            later,
            extra_key,
        ],
    });
    fs::write(&path, serde_json::to_string(&file).unwrap()).unwrap();
    let store = VisualStore::open(&dir).unwrap();
    let mut canvases = store.load(connection).unwrap();
    assert_eq!(canvases.canvases.len(), 1);
    assert_eq!(canvases.unread(), 2);
    assert!(canvases.is_unread("public", "later"));
    assert!(!canvases.is_unread("public", "orders"), "read");
    assert!(!canvases.is_unread("sales", "later"), "of another schema");
    assert_eq!(canvases.canvases[0].view.layout.zoom, 1.0);
    canvases.canvases[0].view.layout.zoom = 2.0;
    store.save(connection, &canvases).unwrap();
    let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["theme"], json!({"kept": true}));
    assert_eq!(saved["canvases"][0]["pinned"], json!([1, 2]));
    assert_eq!(saved["canvases"][0]["layout"]["grid"], json!(8));
    assert_eq!(saved["canvases"][0]["layout"]["zoom"], json!(2.0));
    assert_eq!(saved["canvases"][1], later);
    assert_eq!(saved["canvases"][2], extra_key);

    let mut replaced = store.load(connection).unwrap();
    replaced.set(Canvas::new(
        "public",
        "later",
        Query::of_table(SourceId(1), "l", table("later", &[])),
    ));
    assert_eq!(replaced.unread(), 1);
    assert!(replaced.get("public", "later").is_some());
    assert!(replaced.remove("public", "extra"));
    assert!(!replaced.remove("public", "extra"));
    assert_eq!(replaced.unread(), 0);
    assert!(replaced.remove("public", "orders"));
    assert_eq!(replaced.canvases.len(), 1);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_canvas_naming_both_a_table_and_a_subquery_is_unread() {
    let dir = temp_dir("both");
    fs::create_dir_all(&dir).unwrap();
    let connection = ConnectionId::new();
    let both = json!({
        "namespace": "public",
        "table": "t",
        "query": {"sources": [{"id": 1, "alias": "t",
            "table": {"namespace": "public", "name": "t"},
            "subquery": {"sources": []}}]},
    });
    let row = json!({
        "namespace": "public",
        "table": "u",
        "query": {"sources": [], "fields": [{"show": true}]},
    });
    fs::write(
        dir.join(format!("{connection}.json")),
        json!({"version": 1, "canvases": [both, row]}).to_string(),
    )
    .unwrap();
    let store = VisualStore::open(&dir).unwrap();
    let canvases = store.load(connection).unwrap();
    assert_eq!(canvases.canvases.len(), 0);
    assert_eq!(canvases.unread(), 2);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_broken_or_newer_file_is_an_error_and_stays_as_it_is() {
    let dir = temp_dir("broken");
    fs::create_dir_all(&dir).unwrap();
    let store = VisualStore::open(&dir).unwrap();
    let cases = [
        ("{\"version\": 1,\n  \"canvases\": [\n", "invalid"),
        ("{\"canvases\": []}", "invalid"),
        ("{\"version\": 1, \"canvases\": {}}", "invalid"),
        ("{\"version\": 2, \"canvases\": []}", "newer"),
    ];
    for (text, kind) in cases {
        let connection = ConnectionId::new();
        let path = dir.join(format!("{connection}.json"));
        fs::write(&path, text).unwrap();
        let loaded = store.load(connection);
        match kind {
            "invalid" => assert!(
                matches!(loaded, Err(StoreError::Invalid { .. })),
                "{text}: {loaded:?}"
            ),
            _ => assert!(
                matches!(loaded, Err(StoreError::Newer { found: 2, .. })),
                "{text}: {loaded:?}"
            ),
        }
        let mut canvases = Canvases::default();
        canvases.set(full_canvas());
        let saved = store.save(connection, &canvases);
        assert!(saved.is_err(), "{text}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
    let connection = ConnectionId::new();
    let path = dir.join(format!("{connection}.json"));
    fs::write(&path, "{\"version\": 1,\n\"canvases\": [}").unwrap();
    let Err(StoreError::Invalid { line, column, .. }) = store.load(connection) else {
        panic!("invalid")
    };
    assert_eq!((line, column), (2, 14));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn files_only_the_user_can_read_one_per_connection() {
    let dir = temp_dir("modes");
    let store = VisualStore::open(&dir).unwrap();
    assert_eq!(store.dir(), dir);
    assert_eq!(mode(&dir), 0o700);
    let (a, b) = (ConnectionId::new(), ConnectionId::new());
    let mut canvases = Canvases::default();
    canvases.set(full_canvas());
    store.save(a, &canvases).unwrap();
    store.save(b, &Canvases::default()).unwrap();
    assert_eq!(mode(&store.path(a)), 0o600);
    assert_eq!(store.load(b).unwrap().canvases.len(), 0);
    assert_eq!(store.load(a).unwrap().canvases.len(), 1);
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut expected = vec![
        format!("{a}.json"),
        format!("{b}.json"),
        "visual.lock".into(),
    ];
    expected.sort();
    assert_eq!(names, expected);

    assert!(store.forget(a).unwrap());
    assert!(!store.forget(a).unwrap());
    assert!(!store.path(a).exists());
    assert_eq!(store.load(a).unwrap(), Canvases::default());
    assert!(store.path(b).exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_second_app_cannot_open_the_folder() {
    let dir = temp_dir("lock");
    let store = VisualStore::open(&dir).unwrap();
    assert!(matches!(
        VisualStore::open(&dir),
        Err(StoreError::WorkspaceInUse { .. })
    ));
    drop(store);
    VisualStore::open(&dir).unwrap();
    fs::remove_dir_all(&dir).unwrap();
}
