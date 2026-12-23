use qd_core::{
    AutoKind, ColumnInfo, ConnectionConfig, DbKind, Deferrable, FkAction, Generated, IndexInfo,
    KeyInfo, KeyKind, Namespace, Reference, Relation, RelationDetails, RelationKind,
    RelationProperties, Result, ServerInfo, TransactionStatus, TriggerEvent, TriggerInfo,
    TriggerTiming,
};
use qd_driver::conformance::Target;
use qd_driver::conformance::insert::Inserts;
use qd_driver::conformance::meta::{MetaTarget, NAMESPACE, ODD_NAME};
use qd_driver::conformance::safety::{ReadOnly, Transactions};
use qd_driver::testing::{FakeCatalog, FakeDriver, FakeNamespace, FakeRelation};
use qd_driver::{BoxFuture, Driver};

struct FakeTarget {
    driver: FakeDriver,
}

impl FakeTarget {
    fn new() -> Self {
        let driver = FakeDriver::new(DbKind::Postgres);
        driver.server().set_catalog(fixture());
        Self { driver }
    }
}

impl Target for FakeTarget {
    fn driver(&self) -> &dyn Driver {
        &self.driver
    }

    fn config(&self) -> ConnectionConfig {
        ConnectionConfig::new(DbKind::Postgres)
    }

    fn select_rows(&self, n: u64) -> String {
        format!("rows {n}")
    }

    fn update_three_rows(&self) -> (Vec<String>, String) {
        (Vec::new(), "update 3".to_owned())
    }

    fn slow_query(&self) -> String {
        "sleep 30000".to_owned()
    }

    fn unknown_type(&self) -> Option<String> {
        Some("other".to_owned())
    }

    fn running_slow_queries(&self) -> BoxFuture<'_, Result<Option<usize>>> {
        let server = self.driver.server();
        Box::pin(async move { Ok(Some(server.running())) })
    }

    /// Nothing turns the fake's read-only mode off.
    fn read_only(&self, _server: &ServerInfo) -> Option<ReadOnly> {
        Some(ReadOnly {
            setup: Vec::new(),
            teardown: Vec::new(),
            probe: None,
            reads: vec!["rows 2".to_owned(), "select 1".to_owned()],
            writes: ["update 1", "insert into t", "select nextval"]
                .map(str::to_owned)
                .to_vec(),
            turns_off: Vec::new(),
            closes_when_turned_off: true,
            turns_off_unreported: Vec::new(),
            write: "update 1".to_owned(),
            count_written: "count writes".to_owned(),
        })
    }

    fn inserts(&self) -> Option<Inserts> {
        None
    }

    fn transactions(&self) -> Option<Transactions> {
        Some(Transactions {
            begin: "begin".to_owned(),
            commit: "commit".to_owned(),
            rollback: "rollback".to_owned(),
            savepoint: "savepoint a".to_owned(),
            rollback_to_savepoint: "rollback to savepoint a".to_owned(),
            after_error: TransactionStatus::Failed,
        })
    }
}

/// The fixture is already in the fake server's catalog, so there is nothing to run.
impl MetaTarget for FakeTarget {
    fn reset_namespace(&self, _: &str) -> Vec<String> {
        Vec::new()
    }

    fn fixture(&self, _: &str) -> Vec<String> {
        Vec::new()
    }

    fn child_column_types(&self, _: &str) -> Vec<String> {
        CHILD_TYPES.map(str::to_owned).to_vec()
    }

    fn system_namespaces(&self) -> Vec<String> {
        vec!["pg_catalog".to_owned()]
    }

    fn lists_unreadable(&self) -> bool {
        false
    }

    fn makes_tables(&self) -> bool {
        false
    }

    fn gauge_auto(&self) -> AutoKind {
        AutoKind::Identity { always: true }
    }

    fn label_collation(&self) -> String {
        "C".to_owned()
    }

    fn index_method(&self) -> Option<String> {
        Some("btree".to_owned())
    }

    fn included_columns(&self) -> bool {
        true
    }

    fn deferrable_keys(&self) -> bool {
        true
    }

    fn key_checks(&self) -> (Option<bool>, Option<bool>) {
        (Some(true), Some(true))
    }

    fn check_marks(&self) -> (Option<bool>, Option<bool>) {
        (Some(true), Some(true))
    }
}

qd_driver::conformance_tests!(FakeTarget::new());
qd_driver::introspector_tests!(FakeTarget::new());

const CHILD_TYPES: [&str; 6] = [
    "integer",
    "integer",
    "varchar(40)",
    "decimal(10,2)",
    "qd_meta.mood",
    "text",
];

fn fixture() -> FakeCatalog {
    let mut relations = vec![
        table("CamelCase", &["Id"], Vec::new(), Vec::new()),
        table(
            "Order",
            &["id", "select"],
            vec![primary_index("Order_pkey")],
            vec![key("Order_pkey", KeyKind::Primary, &["id"])],
        ),
        child(),
        table("child_names", &["id", "name"], Vec::new(), Vec::new()),
        gauge(),
        table(ODD_NAME, &["x"], Vec::new(), Vec::new()),
        table(
            "loose",
            &["id", "code"],
            vec![index("loose_code_key", &["code"], true)],
            vec![key("loose_code_key", KeyKind::Unique, &["code"])],
        ),
        table(
            "pair",
            &["a", "b", "note"],
            vec![IndexInfo {
                primary: true,
                ..index("pair_pkey", &["a", "b"], true)
            }],
            vec![key("pair_pkey", KeyKind::Primary, &["a", "b"])],
        ),
        parent(),
        table("secret", &["x"], Vec::new(), Vec::new()),
    ];
    relations[3].relation.kind = RelationKind::View;
    relations[3].ddl =
        format!("CREATE VIEW {NAMESPACE}.child_names AS SELECT id, name FROM {NAMESPACE}.child;");
    FakeCatalog {
        namespaces: vec![
            FakeNamespace {
                namespace: Namespace {
                    name: "public".to_owned(),
                    is_default: true,
                },
                relations: Vec::new(),
            },
            FakeNamespace {
                namespace: Namespace {
                    name: NAMESPACE.to_owned(),
                    is_default: false,
                },
                relations,
            },
        ],
    }
}

fn child() -> FakeRelation {
    let mut child = table(
        "child",
        &[],
        vec![
            primary_index("child_pk"),
            index("child_name_idx", &["name"], false),
        ],
        vec![
            key("child_pk", KeyKind::Primary, &["id"]),
            key(
                "child_parent_fk",
                KeyKind::Foreign {
                    namespace: NAMESPACE.to_owned(),
                    relation: "parent".to_owned(),
                    columns: vec!["id".to_owned()],
                    on_delete: Some(FkAction::Cascade),
                    on_update: Some(FkAction::NoAction),
                    deferrable: None,
                    enforced: Some(true),
                    validated: Some(true),
                },
                &["parent_id"],
            ),
            key(
                "child_amount_check",
                KeyKind::Check {
                    expression: "amount >= 0".to_owned(),
                    enforced: Some(true),
                    validated: Some(true),
                },
                &["amount"],
            ),
        ],
    );
    child.relation.comment = Some("rows under a parent".to_owned());
    child.details.columns = ["id", "parent_id", "name", "amount", "mood", "note"]
        .into_iter()
        .zip(CHILD_TYPES)
        .enumerate()
        .map(|(i, (name, type_name))| ColumnInfo {
            name: name.to_owned(),
            type_name: type_name.to_owned(),
            nullable: i >= 3,
            default: (name == "name").then(|| "'none'".to_owned()),
            comment: (name == "note").then(|| "free text".to_owned()),
            primary_key: name == "id",
            length: (name == "name").then_some(40),
            precision: (name == "amount").then_some(10),
            scale: (name == "amount").then_some(2),
            auto: (name == "id").then_some(AutoKind::Serial),
            ..ColumnInfo::default()
        })
        .collect();
    child.ddl = "CREATE TABLE qd_meta.child (... CONSTRAINT child_parent_fk ..., \
                 CONSTRAINT child_amount_check ...);"
        .to_owned();
    child
}

fn parent() -> FakeRelation {
    let mut parent = table(
        "parent",
        &["id", "code"],
        vec![
            primary_index("parent_pk"),
            index("parent_code_key", &["code"], true),
        ],
        vec![
            key("parent_pk", KeyKind::Primary, &["id"]),
            key("parent_code_key", KeyKind::Unique, &["code"]),
        ],
    );
    let reference = |relation: &str, name: &str, column: &str, referenced: &str| Reference {
        name: Some(name.to_owned()),
        namespace: NAMESPACE.to_owned(),
        relation: relation.to_owned(),
        columns: vec![column.to_owned()],
        referenced: vec![referenced.to_owned()],
        on_delete: Some(FkAction::Cascade),
        on_update: Some(FkAction::NoAction),
    };
    parent.references = vec![
        reference("child", "child_parent_fk", "parent_id", "id"),
        Reference {
            on_delete: Some(FkAction::SetNull),
            on_update: Some(FkAction::Cascade),
            ..reference("gauge", "gauge_parent_fk", "parent_code", "code")
        },
    ];
    parent
}

/// `gauge` as PostgreSQL reads it.
fn gauge() -> FakeRelation {
    let mut gauge = table(
        "gauge",
        &[],
        vec![
            primary_index("gauge_pk"),
            IndexInfo {
                include: vec!["price".to_owned()],
                ..index("gauge_code_include", &["parent_code"], false)
            },
            IndexInfo {
                descending: vec![true, false],
                predicate: Some("(price IS NOT NULL)".to_owned()),
                ..index("gauge_label_desc", &["label", "price"], false)
            },
        ],
        vec![
            key("gauge_pk", KeyKind::Primary, &["id"]),
            key(
                "gauge_parent_fk",
                KeyKind::Foreign {
                    namespace: NAMESPACE.to_owned(),
                    relation: "parent".to_owned(),
                    columns: vec!["code".to_owned()],
                    on_delete: Some(FkAction::SetNull),
                    on_update: Some(FkAction::Cascade),
                    deferrable: Some(Deferrable::InitiallyDeferred),
                    enforced: Some(true),
                    validated: Some(true),
                },
                &["parent_code"],
            ),
        ],
    );
    let column = |name: &str, type_name: &str| ColumnInfo {
        name: name.to_owned(),
        type_name: type_name.to_owned(),
        nullable: true,
        ..ColumnInfo::default()
    };
    gauge.details.columns = vec![
        ColumnInfo {
            nullable: false,
            primary_key: true,
            auto: Some(AutoKind::Identity { always: true }),
            ..column("id", "integer")
        },
        ColumnInfo {
            length: Some(20),
            collation: Some("C".to_owned()),
            ..column("parent_code", "character varying(20)")
        },
        ColumnInfo {
            length: Some(30),
            collation: Some("C".to_owned()),
            ..column("label", "character varying(30)")
        },
        ColumnInfo {
            precision: Some(8),
            scale: Some(3),
            ..column("price", "numeric(8,3)")
        },
        ColumnInfo {
            precision: Some(9),
            scale: Some(3),
            generated: Some(Generated {
                expression: Some("(price * (2)::numeric)".to_owned()),
                stored: true,
            }),
            ..column("doubled", "numeric(9,3)")
        },
    ];
    gauge.relation.comment = Some("measured values".to_owned());
    gauge.triggers = vec![TriggerInfo {
        name: "gauge_touch".to_owned(),
        timing: TriggerTiming::After,
        events: vec![TriggerEvent::Update],
        row_level: true,
        enabled: true,
        definition: Some(format!(
            "CREATE TRIGGER gauge_touch AFTER UPDATE ON {NAMESPACE}.gauge FOR EACH ROW \
             EXECUTE FUNCTION {NAMESPACE}.gauge_touch_fn()"
        )),
        function: Some(format!("{NAMESPACE}.gauge_touch_fn")),
    }];
    gauge.properties = RelationProperties {
        estimated_rows: Some(0),
        total_bytes: Some(32_768),
        data_bytes: Some(8_192),
        index_bytes: Some(24_576),
        comment: Some("measured values".to_owned()),
        extra: vec![("Owner".to_owned(), "qd".to_owned())],
        ..RelationProperties::default()
    };
    gauge
}

fn table(
    name: &str,
    columns: &[&str],
    indexes: Vec<IndexInfo>,
    keys: Vec<KeyInfo>,
) -> FakeRelation {
    let relation = Relation {
        name: name.to_owned(),
        kind: RelationKind::Table,
        comment: None,
    };
    let details = RelationDetails {
        columns: columns
            .iter()
            .map(|column| ColumnInfo {
                name: (*column).to_owned(),
                type_name: "integer".to_owned(),
                nullable: true,
                primary_key: keys.iter().any(|key| {
                    key.kind == KeyKind::Primary && key.columns.iter().any(|c| c == column)
                }),
                ..ColumnInfo::default()
            })
            .collect(),
        indexes,
        keys,
    };
    FakeRelation {
        ddl: format!("CREATE TABLE {NAMESPACE}.{name} (…);"),
        ..FakeRelation::new(relation, details)
    }
}

fn primary_index(name: &str) -> IndexInfo {
    IndexInfo {
        primary: true,
        ..index(name, &["id"], true)
    }
}

fn index(name: &str, columns: &[&str], unique: bool) -> IndexInfo {
    IndexInfo {
        name: name.to_owned(),
        columns: columns.iter().map(|c| (*c).to_owned()).collect(),
        unique,
        primary: false,
        method: Some("btree".to_owned()),
        descending: vec![false; columns.len()],
        usable: true,
        ..IndexInfo::default()
    }
}

fn key(name: &str, kind: KeyKind, columns: &[&str]) -> KeyInfo {
    KeyInfo {
        name: Some(name.to_owned()),
        kind,
        columns: columns.iter().map(|c| (*c).to_owned()).collect(),
    }
}
