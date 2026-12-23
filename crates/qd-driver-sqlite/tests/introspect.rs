//! Metadata on SQLite beyond the shared suite: DDL and details as snapshots, DDL that runs again,
//! an attached database with an odd name, `temp`, a view over a dropped table, what is read from
//! the `CREATE` text, row counts after `ANALYZE`, literals, and the 1,000-table timings
//! (`--ignored`).

mod common;

use common::{SqliteTarget, config, connect, run};
use qd_core::{
    AutoKind, DbKind, FkAction, KeyKind, RelationKind, TriggerEvent, TriggerTiming, Value,
};
use qd_driver::conformance::meta::{ODD_NAME, prepare};
use qd_driver::conformance::{Target, scale, wide};
use qd_driver::{Introspector, Session};

/// Fixture relations in the order their DDL can run.
const RELATIONS: [&str; 7] = [
    "parent",
    "child",
    "child_names",
    "events",
    "Order",
    "CamelCase",
    ODD_NAME,
];

fn slug(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

async fn ddl(
    introspector: &dyn Introspector,
    session: &mut dyn Session,
    namespace: &str,
    name: &str,
) -> String {
    introspector
        .ddl(session, namespace, name)
        .await
        .unwrap_or_else(|error| panic!("ddl of {name}: {error}"))
        .unwrap_or_else(|| panic!("{name} exists"))
}

async fn fixture() -> (SqliteTarget, Box<dyn Session>) {
    let target = SqliteTarget::new();
    prepare(&target).await;
    let session = connect(&target.config()).await;
    (target, session)
}

#[tokio::test(flavor = "multi_thread")]
async fn ddl_and_details_match_snapshots() {
    let (target, mut session) = fixture().await;
    let introspector = target.driver().introspector();
    for name in RELATIONS {
        let text = ddl(introspector.as_ref(), session.as_mut(), "main", name).await;
        insta::assert_snapshot!(format!("ddl_{}", slug(name)), text, name);
    }
    let details = introspector
        .details(session.as_mut(), "main", "child")
        .await
        .unwrap()
        .unwrap();
    insta::assert_debug_snapshot!("details_child", details);
    session.close().await.unwrap();
}

/// The DDL of every fixture relation, run into a new file, builds relations whose DDL reads
/// back the same.
#[tokio::test(flavor = "multi_thread")]
async fn ddl_recreates_each_relation() {
    let (target, mut session) = fixture().await;
    let introspector = target.driver().introspector();
    let mut before = Vec::new();
    for name in RELATIONS {
        before.push(ddl(introspector.as_ref(), session.as_mut(), "main", name).await);
    }
    session.close().await.unwrap();

    let file = target.dir().path("ddl_check.db");
    let mut session = connect(&config(&file, &[("mode", "rwc")])).await;
    for text in &before {
        for statement in qd_sql::split(text, DbKind::Sqlite) {
            let sql = statement.text(text);
            if let Err(error) = run(session.as_mut(), sql).await {
                panic!("{error}\n{sql}");
            }
        }
    }
    for (name, before) in RELATIONS.iter().zip(&before) {
        let after = ddl(introspector.as_ref(), session.as_mut(), "main", name).await;
        assert_eq!(*before, after, "DDL of {name} changed");
    }
    session.close().await.unwrap();
}

/// An attached database is a namespace; its name goes into `"…".sqlite_schema` quoted, and into
/// the `pragma_*` functions as a literal. `temp` shows once it holds a table.
#[tokio::test(flavor = "multi_thread")]
async fn attached_and_temp_namespaces() {
    let (target, mut session) = fixture().await;
    let introspector = target.driver().introspector();
    let ns = r#"it's "other""#;
    let file = target.dir().path("other.db");
    let attach = format!(
        "attach database {} as \"{}\"",
        qd_sql::quote_literal(&file.to_string_lossy(), DbKind::Sqlite),
        ns.replace('"', "\"\"")
    );
    run(session.as_mut(), &attach).await.expect("attach");
    let quoted = format!("\"{}\"", ns.replace('"', "\"\""));
    for sql in [
        format!("create table {quoted}.base (id integer primary key, label text unique)"),
        format!(
            "create table {quoted}.refs (base_id integer constraint refs_base references base, \
             x text)"
        ),
        format!("create index {quoted}.refs_x on refs (x)"),
        "create temp table scratch (x)".to_owned(),
    ] {
        run(session.as_mut(), &sql).await.expect(&sql);
    }

    let namespaces = introspector.namespaces(session.as_mut()).await.unwrap();
    let names: Vec<(&str, bool)> = namespaces
        .iter()
        .map(|n| (n.name.as_str(), n.is_default))
        .collect();
    assert_eq!(names, [(ns, false), ("main", true), ("temp", false)]);

    let relations = introspector.relations(session.as_mut(), ns).await.unwrap();
    let listed: Vec<(&str, RelationKind)> = relations
        .iter()
        .map(|r| (r.name.as_str(), r.kind))
        .collect();
    assert_eq!(
        listed,
        [("base", RelationKind::Table), ("refs", RelationKind::Table)]
    );
    let columns = introspector
        .columns(session.as_mut(), ns, &["refs", "child"])
        .await
        .unwrap();
    assert_eq!(columns.keys().collect::<Vec<_>>(), ["refs"]);
    let refs = introspector
        .details(session.as_mut(), ns, "refs")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(refs.indexes.len(), 1, "{:?}", refs.indexes);
    assert_eq!(
        refs.keys[0].kind,
        KeyKind::Foreign {
            namespace: ns.to_owned(),
            relation: "base".to_owned(),
            columns: vec!["id".to_owned()],
            on_delete: Some(FkAction::NoAction),
            on_update: Some(FkAction::NoAction),
            deferrable: None,
            enforced: None,
            validated: None,
        },
        "a reference without columns names the primary key"
    );
    assert_eq!(refs.keys[0].name.as_deref(), Some("refs_base"));
    let references = introspector
        .references(session.as_mut(), ns, "base")
        .await
        .unwrap()
        .expect("base exists");
    let found: Vec<(&str, &str, Option<&str>)> = references
        .iter()
        .map(|r| (r.namespace.as_str(), r.relation.as_str(), r.name.as_deref()))
        .collect();
    assert_eq!(found, [(ns, "refs", Some("refs_base"))]);
    assert_eq!(
        introspector
            .references(session.as_mut(), "main", "base")
            .await
            .unwrap(),
        None
    );
    let text = ddl(introspector.as_ref(), session.as_mut(), ns, "refs").await;
    assert!(text.contains("CREATE INDEX refs_x"), "{text}");
    assert!(
        introspector
            .ddl(session.as_mut(), "main", "refs")
            .await
            .unwrap()
            .is_none()
    );
    let temp = introspector
        .relations(session.as_mut(), "temp")
        .await
        .unwrap();
    assert_eq!(temp.len(), 1);
    session.close().await.unwrap();
}

/// The numbers 1 to 300 as `n(value)`: the SQLite built into the drivers has no
/// `generate_series`.
const NUMBERS: &str =
    "with recursive n(value) as (select 1 union all select value + 1 from n where value < 300)";

/// Sizes of an attached database and of `temp` read from their own `dbstat`; an index whose
/// `CREATE INDEX` spelled the table in another case, the automatic index of a `unique` column
/// and a table `WITHOUT ROWID` count as `properties` counts them; tables of `sqlite_` do not show.
#[tokio::test(flavor = "multi_thread")]
async fn sizes_of_every_namespace_match_properties() {
    let (target, mut session) = fixture().await;
    let introspector = target.driver().introspector();
    let ns = r#"it's "sized""#;
    let file = target.dir().path("sized.db");
    let attach = format!(
        "attach database {} as \"{}\"",
        qd_sql::quote_literal(&file.to_string_lossy(), DbKind::Sqlite),
        ns.replace('"', "\"\"")
    );
    run(session.as_mut(), &attach).await.expect("attach");
    let quoted = format!("\"{}\"", ns.replace('"', "\"\""));
    for sql in [
        format!(
            "create table {quoted}.\"Mixed\" (id integer primary key autoincrement, \
             label text unique, note text)"
        ),
        format!("create index {quoted}.mixed_note on mixed (note)"),
        format!("create table {quoted}.keyed (k text primary key, v blob) without rowid"),
        format!(
            "insert into {quoted}.\"Mixed\" (label, note) {NUMBERS} \
             select 'label ' || value, hex(randomblob(200)) from n"
        ),
        format!("insert into {quoted}.keyed {NUMBERS} select 'k' || value, randomblob(300) from n"),
        "create temp table scratch (x)".to_owned(),
        "insert into scratch values (1)".to_owned(),
    ] {
        run(session.as_mut(), &sql).await.expect(&sql);
    }

    for namespace in [ns, "temp", "main"] {
        let sizes = introspector
            .table_sizes(session.as_mut(), namespace)
            .await
            .unwrap();
        let relations = introspector
            .relations(session.as_mut(), namespace)
            .await
            .unwrap();
        for relation in &relations {
            let properties = introspector
                .properties(session.as_mut(), namespace, &relation.name)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                sizes.get(&relation.name).copied(),
                properties.size(),
                "{namespace}.{}",
                relation.name
            );
        }
        let names: Vec<&String> = relations.iter().map(|r| &r.name).collect();
        assert!(
            sizes.keys().all(|name| names.contains(&name)),
            "{namespace}: {sizes:?}"
        );
    }
    let sizes = introspector
        .table_sizes(session.as_mut(), ns)
        .await
        .unwrap();
    assert_eq!(
        sizes.keys().map(String::as_str).collect::<Vec<_>>(),
        ["Mixed", "keyed"]
    );
    let mixed = sizes["Mixed"];
    assert!(mixed.data_bytes > 60_000, "{mixed:?}");
    assert!(
        mixed.index_bytes > 2 * 4096,
        "two indexes: the one of `unique` and `mixed_note` ({mixed:?})"
    );
    assert_eq!(mixed.total_bytes, mixed.data_bytes + mixed.index_bytes);
    assert!(sizes["keyed"].data_bytes > 90_000, "{sizes:?}");
    assert_eq!(sizes["keyed"].index_bytes, 0);
    let temp = introspector
        .table_sizes(session.as_mut(), "temp")
        .await
        .unwrap();
    assert_eq!(temp.keys().collect::<Vec<_>>(), ["scratch"]);
    assert!(
        introspector
            .table_sizes(session.as_mut(), "no_such_database")
            .await
            .unwrap()
            .is_empty()
    );
    session.close().await.unwrap();
}

/// A view whose table was dropped fails SQLite's column read; the other relations still come
/// back, and the view is left out.
#[tokio::test(flavor = "multi_thread")]
async fn a_broken_view_leaves_the_rest_readable() {
    let (target, mut session) = fixture().await;
    let introspector = target.driver().introspector();
    for sql in [
        "create table gone (x integer)",
        "create view broken as select x from gone",
        "drop table gone",
    ] {
        run(session.as_mut(), sql).await.expect(sql);
    }
    let columns = introspector
        .columns(session.as_mut(), "main", &["broken", "child", "parent"])
        .await
        .expect("columns");
    assert_eq!(columns.keys().collect::<Vec<_>>(), ["child", "parent"]);
    let relations = introspector
        .relations(session.as_mut(), "main")
        .await
        .unwrap();
    assert!(relations.iter().any(|r| r.name == "broken"));
    assert!(
        introspector
            .details(session.as_mut(), "main", "broken")
            .await
            .is_err()
    );
    session.close().await.unwrap();
}

/// The rowid column, trigger heads, a table matched without case, `WITHOUT ROWID` and `STRICT`,
/// and the row count `ANALYZE` leaves.
#[tokio::test(flavor = "multi_thread")]
async fn parts_read_from_the_create_text() {
    let (target, mut session) = fixture().await;
    let introspector = target.driver().introspector();
    for sql in [
        "create trigger names_insert instead of insert on child_names begin select 1; end",
        "create temp trigger \"BEFORE\" before delete on main.child begin select 1; end",
        "create trigger \"multi word\" before insert on CHILD for each row when new.id > 0 \
         begin select 1; end",
        "create table tidy (id integer primary key, x integer) strict",
        "insert into parent (id, code) values (1, 'a'), (2, 'b'), (3, 'c')",
        "analyze",
    ] {
        run(session.as_mut(), sql).await.expect(sql);
    }

    let child = introspector
        .details(session.as_mut(), "main", "child")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(child.columns[0].auto, Some(AutoKind::RowId));
    let events = introspector
        .details(session.as_mut(), "main", "events")
        .await
        .unwrap()
        .unwrap();
    assert!(
        events.columns.iter().all(|c| c.auto.is_none()),
        "{events:?}"
    );
    let twice = events
        .columns
        .iter()
        .find(|c| c.name == "id_twice")
        .unwrap();
    let generated = twice.generated.as_ref().expect("id_twice is generated");
    assert_eq!(
        (generated.expression.as_deref(), generated.stored),
        (Some("id * 2"), true)
    );

    let triggers = introspector
        .triggers(session.as_mut(), "main", "child")
        .await
        .unwrap()
        .unwrap();
    let heads: Vec<(&str, TriggerTiming, &[TriggerEvent])> = triggers
        .iter()
        .map(|t| (t.name.as_str(), t.timing, t.events.as_slice()))
        .collect();
    // `BEFORE` lives in `temp`, so `main` does not list it.
    assert_eq!(
        heads,
        [
            (
                "child_touches_parent",
                TriggerTiming::After,
                [TriggerEvent::Update].as_slice()
            ),
            ("multi word", TriggerTiming::Before, &[TriggerEvent::Insert]),
        ]
    );
    let view = introspector
        .triggers(session.as_mut(), "main", "child_names")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(view.len(), 1);
    assert_eq!(
        (view[0].timing, view[0].events.as_slice()),
        (TriggerTiming::InsteadOf, [TriggerEvent::Insert].as_slice())
    );

    let label = |properties: &qd_core::RelationProperties, label: &str| {
        properties
            .extra
            .iter()
            .find(|(l, _)| l == label)
            .map(|(_, value)| value.clone())
    };
    let events = introspector
        .properties(session.as_mut(), "main", "events")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(label(&events, "Without rowid").as_deref(), Some("Yes"));
    assert_eq!(label(&events, "Strict"), None);
    let tidy = introspector
        .properties(session.as_mut(), "main", "tidy")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(label(&tidy, "Strict").as_deref(), Some("Yes"));
    assert_eq!(
        tidy.estimated_rows, None,
        "an empty table gets no sqlite_stat1 row"
    );
    let parent = introspector
        .properties(session.as_mut(), "main", "parent")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(parent.estimated_rows, Some(3));
    assert!(parent.index_bytes.unwrap() > 0, "{parent:?}");
    assert!(parent.extra.is_empty(), "{parent:?}");
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn literals_reach_sqlite_intact() {
    let target = SqliteTarget::new();
    let mut session = connect(&target.config()).await;
    for text in [
        "",
        "it's",
        r"a\b",
        r"ends with \",
        "x' or '1' = '1",
        "two\nlines",
        "Říz káva 注文 🧾",
    ] {
        let sql = format!("select {}", qd_sql::quote_literal(text, DbKind::Sqlite));
        let rows = run(session.as_mut(), &sql).await.expect(&sql).1;
        assert_eq!(rows, [vec![Value::Text(text.to_owned())]], "{sql}");
    }
    session.close().await.unwrap();
}

/// `cargo test --release -p qd-driver-sqlite --test introspect -- --ignored --nocapture`. Builds
/// the schema in a new file each run, then prints the timings.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "1,000-table timings"]
async fn scale_timings() {
    scale::measure(&SqliteTarget::new()).await;
}

/// `cargo test --release -p qd-driver-sqlite --test introspect wide -- --ignored --nocapture`: the
/// four reads of the Properties tab on a 101-column table with 21 foreign keys, and the references
/// of a table 300 others point at.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "wide table timings"]
async fn wide_timings() {
    wide::measure(&SqliteTarget::new()).await;
}
