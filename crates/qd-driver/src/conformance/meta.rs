//! The [`Introspector`](crate::Introspector) cases, run against one set of test tables that
//! every database builds in its own SQL ([`MetaTarget::fixture`]):
//!
//! | Relation | Columns, keys |
//! |---|---|
//! | `parent` | `id` integer primary key; `code` varchar(20) not null, unique `parent_code_key` |
//! | `child`, comment `rows under a parent` | `id` integer primary key, filled by the database (identity, auto-increment); `parent_id` integer not null, foreign key `child_parent_fk` to `parent (id)`; `name` varchar(40) not null default `'none'`; `amount` decimal(10,2), check `child_amount_check` `amount >= 0`; `mood` an enum of `ok`, `bad` where the database has one; `note` text, comment `free text`. Index `child_name_idx` on `name` |
//! | `child_names` | view: `select id, name from child` |
//! | `Order` | `id` integer primary key; `select` integer |
//! | `CamelCase` | `Id` integer |
//! | `pair` | `a`, `b` integer not null, primary key `(a, b)`; `note` text |
//! | `loose` | `id` integer; `code` varchar(20) not null, unique `loose_code_key`; no primary key |
//! | [`ODD_NAME`] | `x` integer |
//! | `secret` | `x` integer; [`MetaTarget::restricted`] may not read it |
//! | `gauge`, comment `measured values` | `id` integer primary key `gauge_pk`, filled by the database; `parent_code` varchar(20), foreign key `gauge_parent_fk` to `parent (code)` on update cascade on delete set null, deferrable initially deferred where the database can; `label` varchar(30) with a collation other than the default ([`MetaTarget::label_collation`]); `price` decimal(8,3); `doubled` stored as `price * 2`. Index `gauge_label_desc` on `label desc, price`, where `price is not null` if the database has partial indexes; index `gauge_code_include` on `parent_code` including `price` if it has included columns. Trigger `gauge_touch` after update; PostgreSQL runs `gauge_touch_fn()`. [`MetaTarget::restricted`] may read it |
//!
//! Generate the tests with [`introspector_tests!`](crate::introspector_tests), as for
//! [`conformance_tests!`](crate::conformance_tests).

use qd_core::{
    AutoKind, ColumnInfo, ConnectionConfig, Deferrable, FkAction, KeyInfo, KeyKind, MetadataLimit,
    Relation, RelationKind, RelationProperties, TriggerEvent, TriggerTiming,
};
use secrecy::SecretString;

pub use super::copy::tables_are_made_again_elsewhere;
use super::{Target, connect};
use crate::{Introspector, Session, read_rows};

/// The fixture's namespace unless [`MetaTarget::namespace`] says otherwise; [`prepare`] rebuilds
/// it once per test binary and server.
pub const NAMESPACE: &str = "qd_meta";
/// A table name with a space, both quote marks and a backslash.
pub const ODD_NAME: &str = r#"it's "odd" \ name"#;
pub const CHILD_COLUMNS: [&str; 6] = ["id", "parent_id", "name", "amount", "mood", "note"];

pub trait MetaTarget: Target {
    /// Where the fixture lives. SQLite keeps it in `main`: an attached database lasts only as long
    /// as the session that attached it.
    fn namespace(&self) -> String {
        NAMESPACE.to_owned()
    }

    /// Where [`scale`](super::scale) builds its schema.
    fn scale_namespace(&self) -> String {
        super::scale::NAMESPACE.to_owned()
    }

    /// Where [`wide`](super::wide) builds its schema.
    fn wide_namespace(&self) -> String {
        super::wide::NAMESPACE.to_owned()
    }

    /// The user that builds the fixture, when the target's own may not (MySQL: creating a
    /// database and a user takes `root`). `None`: the target's own.
    fn admin(&self) -> Option<(ConnectionConfig, Option<SecretString>)> {
        None
    }

    /// Statements that drop `namespace` with everything in it, if it exists, and create it empty.
    fn reset_namespace(&self, namespace: &str) -> Vec<String>;

    /// Statements that make an empty `namespace` for [`copy`](super::copy), in the session that
    /// then copies into it.
    fn copy_namespace(&self, namespace: &str) -> Vec<String> {
        self.reset_namespace(namespace)
    }

    /// False when running a script makes no table to read back: the fake driver's catalog stays
    /// as it was given.
    fn makes_tables(&self) -> bool {
        true
    }

    /// Statements that build the test tables (module docs) in the empty `namespace`, plus whatever
    /// [`MetaTarget::extra_relations`] and [`MetaTarget::restricted`] need.
    fn fixture(&self, namespace: &str) -> Vec<String>;

    /// Type names of `child`'s columns, in order, as the catalog reports them.
    fn child_column_types(&self, namespace: &str) -> Vec<String>;

    /// Namespaces the database keeps for itself, never listed.
    fn system_namespaces(&self) -> Vec<String>;

    /// Relations the fixture adds beyond the shared ones.
    fn extra_relations(&self) -> Vec<Relation> {
        Vec::new()
    }

    /// False when the database keeps no comments (SQLite).
    fn has_comments(&self) -> bool {
        true
    }

    /// False when a primary key needs no index: SQLite's `integer primary key` is the rowid.
    fn primary_key_has_index(&self) -> bool {
        true
    }

    /// A user that may read every fixture relation but `secret`. `None` when the database has
    /// no privileges (SQLite).
    fn restricted(&self) -> Option<(ConnectionConfig, Option<SecretString>)> {
        None
    }

    /// Whether the catalog still shows that user `secret` and its columns. PostgreSQL does;
    /// MySQL hides it.
    fn lists_unreadable(&self) -> bool;

    /// How the database fills `gauge.id`.
    fn gauge_auto(&self) -> AutoKind;

    /// `gauge.label`'s collation as [`ColumnInfo::collation`] names it.
    fn label_collation(&self) -> String;

    /// False when the catalog keeps no length, precision or scale apart from the type's text
    /// (SQLite).
    fn declares_sizes(&self) -> bool {
        true
    }

    /// [`IndexInfo::method`](qd_core::IndexInfo::method) of a plain index.
    fn index_method(&self) -> Option<String>;

    /// Indexes with a `where` (all but MySQL and MariaDB).
    fn partial_indexes(&self) -> bool {
        true
    }

    /// Indexes with `include` columns (PostgreSQL, SQL Server).
    fn included_columns(&self) -> bool {
        false
    }

    /// Foreign keys that can be deferred (PostgreSQL, SQLite).
    fn deferrable_keys(&self) -> bool {
        false
    }

    /// `enforced` and `validated` of a plain foreign key.
    fn key_checks(&self) -> (Option<bool>, Option<bool>) {
        (None, None)
    }

    /// `enforced` and `validated` of a plain check constraint.
    fn check_marks(&self) -> (Option<bool>, Option<bool>) {
        (None, None)
    }

    /// Triggers fire for each row (all but SQL Server, whose triggers fire once per statement).
    fn row_level_triggers(&self) -> bool {
        true
    }

    /// Size on disk in [`RelationProperties`](qd_core::RelationProperties).
    fn reports_sizes(&self) -> bool {
        true
    }

    /// [`RelationProperties::limits`](qd_core::RelationProperties::limits) for the user that
    /// owns the fixture.
    fn owner_limits(&self) -> Vec<MetadataLimit> {
        Vec::new()
    }

    /// The same for [`MetaTarget::restricted`].
    fn restricted_limits(&self) -> Vec<MetadataLimit> {
        Vec::new()
    }

    /// Whether [`MetaTarget::restricted`] sees `gauge_touch`.
    fn restricted_sees_triggers(&self) -> bool {
        true
    }
}

/// Generates one `#[tokio::test]` per metadata case, in a module named `introspector`. Takes the
/// same forms as [`conformance_tests!`](crate::conformance_tests).
#[macro_export]
macro_rules! introspector_tests {
    (#[$attr:meta] $target:expr) => {
        $crate::introspector_tests!(@all [#[$attr]] $target);
    };
    ($target:expr) => {
        $crate::introspector_tests!(@all [] $target);
    };
    (@all $attrs:tt $target:expr) => {
        $crate::introspector_tests!(@cases $attrs $target;
            lists_namespaces
            lists_relations
            reads_columns
            reads_details
            reads_ddl
            quoted_names_go_in_as_literals
            unreadable_relation_does_not_fail
            reads_column_details
            reads_index_details
            reads_foreign_key_rules
            reads_references
            reads_triggers
            reads_properties
            reads_table_sizes
            restricted_user_sees_limits
            tables_are_made_again_elsewhere
        );
    };
    (@cases $attrs:tt $target:expr; $($case:ident)*) => {
        mod introspector {
            #[allow(unused_imports)]
            use super::*;
            $(
                $crate::introspector_tests!(@case $attrs $target; $case);
            )*
        }
    };
    (@case [$($attr:tt)*] $target:expr; $case:ident) => {
        $($attr)*
        #[::tokio::test(flavor = "multi_thread")]
        async fn $case() {
            let target = $target;
            let _turn = $crate::conformance::meta::turn(stringify!($case)).await;
            $crate::conformance::run($crate::conformance::meta::$case(&target)).await;
        }
    };
}

static CATALOG: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

/// Held for a whole case. Cases read the catalog side by side; the one that makes tables runs
/// alone, as SQL Server may end a catalog read as the victim of a deadlock with its DDL.
#[allow(dead_code)]
pub enum Turn {
    Shared(tokio::sync::RwLockReadGuard<'static, ()>),
    Alone(tokio::sync::RwLockWriteGuard<'static, ()>),
}

pub async fn turn(case: &str) -> Turn {
    if case == "tables_are_made_again_elsewhere" {
        Turn::Alone(CATALOG.write().await)
    } else {
        Turn::Shared(CATALOG.read().await)
    }
}

static PREPARED: tokio::sync::Mutex<Vec<String>> = tokio::sync::Mutex::const_new(Vec::new());

/// Rebuilds the fixture on the target's server, once per test binary: cases run in parallel and
/// only read it afterwards.
pub async fn prepare(target: &dyn MetaTarget) {
    let key = target.config().to_url();
    let mut prepared = PREPARED.lock().await;
    if prepared.contains(&key) {
        return;
    }
    let mut session = connect_admin(target).await;
    let namespace = target.namespace();
    let statements = target
        .reset_namespace(&namespace)
        .into_iter()
        .chain(target.fixture(&namespace));
    for sql in statements {
        if let Err(error) = read_rows(session.as_mut(), &sql).await {
            panic!("fixture statement failed: {error}\n{sql}");
        }
    }
    session.close().await.expect("close");
    prepared.push(key);
}

/// A session as [`MetaTarget::admin`], or as the target's own user.
pub async fn connect_admin(target: &dyn MetaTarget) -> Box<dyn Session> {
    match target.admin() {
        Some((config, secret)) => target
            .driver()
            .connect(&config, secret.as_ref())
            .await
            .unwrap_or_else(|error| panic!("connect as the admin user: {error}")),
        None => connect(target).await,
    }
}

async fn open(
    target: &dyn MetaTarget,
) -> (Box<dyn Session>, std::sync::Arc<dyn Introspector>, String) {
    prepare(target).await;
    (
        connect(target).await,
        target.driver().introspector(),
        target.namespace(),
    )
}

/// The fixture namespace is listed; exactly one namespace is the default; system ones are not.
pub async fn lists_namespaces(target: &dyn MetaTarget) {
    let (mut session, introspector, ns) = open(target).await;
    let namespaces = introspector
        .namespaces(session.as_mut())
        .await
        .expect("namespaces");
    let names: Vec<&str> = namespaces.iter().map(|n| n.name.as_str()).collect();
    assert!(names.contains(&ns.as_str()), "{names:?}");
    assert_sorted(&names);
    let defaults: Vec<&str> = namespaces
        .iter()
        .filter(|n| n.is_default)
        .map(|n| n.name.as_str())
        .collect();
    assert_eq!(
        defaults.len(),
        1,
        "one default namespace expected: {defaults:?}"
    );
    for system in target.system_namespaces() {
        assert!(!names.contains(&system.as_str()), "{system} is listed");
    }
}

/// Every fixture relation with its kind, sorted by name; nothing else, so partitions stay out.
pub async fn lists_relations(target: &dyn MetaTarget) {
    let (mut session, introspector, ns) = open(target).await;
    let relations = introspector
        .relations(session.as_mut(), &ns)
        .await
        .expect("relations");
    let mut expected: Vec<(String, RelationKind)> = [
        ("parent", RelationKind::Table),
        ("child", RelationKind::Table),
        ("child_names", RelationKind::View),
        ("Order", RelationKind::Table),
        ("CamelCase", RelationKind::Table),
        ("pair", RelationKind::Table),
        ("loose", RelationKind::Table),
        (ODD_NAME, RelationKind::Table),
        ("secret", RelationKind::Table),
        ("gauge", RelationKind::Table),
    ]
    .into_iter()
    .map(|(name, kind)| (name.to_owned(), kind))
    .chain(
        target
            .extra_relations()
            .into_iter()
            .map(|relation| (relation.name, relation.kind)),
    )
    .collect();
    expected.sort();
    let listed: Vec<(String, RelationKind)> = relations
        .iter()
        .map(|relation| (relation.name.clone(), relation.kind))
        .collect();
    assert_eq!(listed, expected);

    let comment = |name: &str| {
        relations
            .iter()
            .find(|relation| relation.name == name)
            .and_then(|relation| relation.comment.as_deref())
    };
    if target.has_comments() {
        assert_eq!(comment("child"), Some("rows under a parent"));
    }
    assert_eq!(comment("parent"), None);

    let missing = introspector
        .relations(session.as_mut(), "qd_no_such_namespace")
        .await
        .expect("relations of a missing namespace");
    assert!(missing.is_empty(), "{missing:?}");
}

/// Columns of several relations in one call: names, types, nullability, defaults, comments in
/// column order; a missing relation is left out.
pub async fn reads_columns(target: &dyn MetaTarget) {
    let (mut session, introspector, ns) = open(target).await;
    let columns = introspector
        .columns(session.as_mut(), &ns, &["child", "Order", "no_such_table"])
        .await
        .expect("columns");
    assert_eq!(
        columns.keys().map(String::as_str).collect::<Vec<_>>(),
        ["Order", "child"]
    );

    let child = &columns["child"];
    let names: Vec<&str> = child.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, CHILD_COLUMNS);
    let types: Vec<String> = child.iter().map(|c| c.type_name.clone()).collect();
    assert_eq!(types, target.child_column_types(&ns));
    let nullable: Vec<bool> = child.iter().map(|c| c.nullable).collect();
    assert_eq!(nullable, [false, false, false, true, true, true]);
    assert_eq!(
        primary_keys(child),
        CHILD_COLUMNS.map(|name| (name, name == "id"))
    );
    for column in child {
        match column.name.as_str() {
            "name" => assert!(
                column
                    .default
                    .as_deref()
                    .is_some_and(|d| d.contains("none")),
                "default of name: {:?}",
                column.default
            ),
            _ => assert_eq!(column.default, None, "default of {}", column.name),
        }
        let comment = (column.name == "note" && target.has_comments()).then_some("free text");
        assert_eq!(
            column.comment.as_deref(),
            comment,
            "comment of {}",
            column.name
        );
    }

    let order: Vec<&str> = columns["Order"].iter().map(|c| c.name.as_str()).collect();
    assert_eq!(order, ["id", "select"]);

    // A key of two columns; a unique, not null column of a table with no primary key is not one,
    // though MySQL's `column_key` calls it `PRI`.
    let keyed = introspector
        .columns(session.as_mut(), &ns, &["pair", "loose"])
        .await
        .expect("columns of pair and loose");
    assert_eq!(
        primary_keys(&keyed["pair"]),
        [("a", true), ("b", true), ("note", false)]
    );
    assert_eq!(
        primary_keys(&keyed["loose"]),
        [("id", false), ("code", false)]
    );

    let none = introspector
        .columns(session.as_mut(), &ns, &[])
        .await
        .expect("columns of no relation");
    assert!(none.is_empty());
}

/// Indexes and keys of `child` and `parent`: the primary key, the plain index, the foreign key
/// with its target, the check with its expression, the unique key.
pub async fn reads_details(target: &dyn MetaTarget) {
    let (mut session, introspector, ns) = open(target).await;
    let child = introspector
        .details(session.as_mut(), &ns, "child")
        .await
        .expect("details")
        .expect("child exists");
    let names: Vec<&str> = child.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, CHILD_COLUMNS);
    assert_eq!(
        primary_keys(&child.columns),
        CHILD_COLUMNS.map(|name| (name, name == "id"))
    );

    if target.primary_key_has_index() {
        let primary = child.indexes.first().expect("indexes of child");
        assert!(
            primary.primary && primary.unique,
            "primary key first: {primary:?}"
        );
        assert_eq!(primary.columns, ["id"]);
    }
    let by_name = child
        .indexes
        .iter()
        .find(|index| index.name == "child_name_idx")
        .unwrap_or_else(|| panic!("child_name_idx in {:?}", child.indexes));
    assert_eq!(by_name.columns, ["name"]);
    assert!(!by_name.unique && !by_name.primary);
    let index_names: Vec<&str> = child
        .indexes
        .iter()
        .filter(|i| !i.primary)
        .map(|i| i.name.as_str())
        .collect();
    assert_sorted(&index_names);

    let kinds: Vec<u8> = child.keys.iter().map(|key| rank(&key.kind)).collect();
    assert!(kinds.is_sorted(), "keys out of order: {:?}", child.keys);
    let primary = child
        .keys
        .iter()
        .find(|key| key.kind == KeyKind::Primary)
        .expect("primary key");
    assert_eq!(primary.columns, ["id"]);
    let foreign = child
        .keys
        .iter()
        .find(|key| key.name.as_deref() == Some("child_parent_fk"))
        .unwrap_or_else(|| panic!("child_parent_fk in {:?}", child.keys));
    assert_eq!(foreign.columns, ["parent_id"]);
    match &foreign.kind {
        KeyKind::Foreign {
            namespace,
            relation,
            columns,
            ..
        } => assert_eq!(
            (namespace.as_str(), relation.as_str(), columns.as_slice()),
            (ns.as_str(), "parent", ["id".to_owned()].as_slice())
        ),
        other => panic!("child_parent_fk is {other:?}"),
    }
    let check = child
        .keys
        .iter()
        .find(|key| key.name.as_deref() == Some("child_amount_check"))
        .unwrap_or_else(|| panic!("child_amount_check in {:?}", child.keys));
    match &check.kind {
        KeyKind::Check {
            expression,
            enforced,
            validated,
        } => {
            assert!(expression.contains("amount"), "{expression}");
            assert_eq!((*enforced, *validated), target.check_marks());
        }
        other => panic!("child_amount_check is {other:?}"),
    }

    let parent = introspector
        .details(session.as_mut(), &ns, "parent")
        .await
        .expect("details")
        .expect("parent exists");
    let unique = parent
        .keys
        .iter()
        .find(|key| key.name.as_deref() == Some("parent_code_key"))
        .unwrap_or_else(|| panic!("parent_code_key in {:?}", parent.keys));
    assert_eq!(unique.kind, KeyKind::Unique);
    assert_eq!(unique.columns, ["code"]);
    assert!(
        parent
            .indexes
            .iter()
            .any(|index| index.unique && !index.primary && index.columns == ["code"]),
        "a unique index on code: {:?}",
        parent.indexes
    );

    let missing = introspector
        .details(session.as_mut(), &ns, "no_such_table")
        .await
        .expect("details of a missing table");
    assert_eq!(missing, None);
}

/// DDL of a table names its constraints; DDL of a view is a view; a missing relation has none.
pub async fn reads_ddl(target: &dyn MetaTarget) {
    let (mut session, introspector, ns) = open(target).await;
    let mut ddl = async |name: &str| {
        introspector
            .ddl(session.as_mut(), &ns, name)
            .await
            .expect("ddl")
            .map(|text| text.to_lowercase())
    };
    let child = ddl("child").await.expect("child exists");
    for part in [
        "create table",
        "child",
        "child_parent_fk",
        "child_amount_check",
    ] {
        assert!(child.contains(part), "{part} not in\n{child}");
    }
    let view = ddl("child_names").await.expect("child_names exists");
    assert!(view.contains("view") && view.contains("child"), "{view}");
    assert_eq!(ddl("no_such_table").await, None);
}

/// Names with quotes, spaces, a backslash or upper case reach the catalog intact, and a name
/// that tries to break out of its literal matches nothing.
pub async fn quoted_names_go_in_as_literals(target: &dyn MetaTarget) {
    let (mut session, introspector, ns) = open(target).await;
    for name in [ODD_NAME, "Order", "CamelCase"] {
        let columns = introspector
            .columns(session.as_mut(), &ns, &[name])
            .await
            .expect("columns");
        assert!(
            columns.get(name).is_some_and(|columns| !columns.is_empty()),
            "no columns for {name}: {columns:?}"
        );
        let details = introspector
            .details(session.as_mut(), &ns, name)
            .await
            .expect("details");
        assert!(details.is_some(), "no details for {name}");
        let ddl = introspector
            .ddl(session.as_mut(), &ns, name)
            .await
            .expect("ddl");
        assert!(ddl.is_some(), "no DDL for {name}");
        let references = introspector
            .references(session.as_mut(), &ns, name)
            .await
            .expect("references");
        assert_eq!(references, Some(Vec::new()), "references of {name}");
        let triggers = introspector
            .triggers(session.as_mut(), &ns, name)
            .await
            .expect("triggers");
        assert_eq!(triggers, Some(Vec::new()), "triggers of {name}");
        let properties = introspector
            .properties(session.as_mut(), &ns, name)
            .await
            .expect("properties");
        assert!(properties.is_some(), "no properties for {name}");
    }

    let breakout = "x' or '1' = '1";
    let columns = introspector
        .columns(session.as_mut(), &ns, &[breakout])
        .await
        .expect("columns");
    assert!(columns.is_empty(), "{columns:?}");
    let references = introspector
        .references(session.as_mut(), &ns, breakout)
        .await
        .expect("references");
    assert_eq!(references, None);
    let triggers = introspector
        .triggers(session.as_mut(), &ns, breakout)
        .await
        .expect("triggers");
    assert_eq!(triggers, None);
    let properties = introspector
        .properties(session.as_mut(), &ns, breakout)
        .await
        .expect("properties");
    assert_eq!(properties, None);
    let relations = introspector
        .relations(session.as_mut(), &format!("{ns}{breakout}"))
        .await
        .expect("relations");
    assert!(relations.is_empty(), "{relations:?}");
}

/// A user who may not read `secret` still lists the namespace without an error; whether
/// `secret` shows is up to the database.
pub async fn unreadable_relation_does_not_fail(target: &dyn MetaTarget) {
    let Some((config, secret)) = target.restricted() else {
        return;
    };
    prepare(target).await;
    let ns = target.namespace();
    let mut session = target
        .driver()
        .connect(&config, secret.as_ref())
        .await
        .unwrap_or_else(|error| panic!("connect as the restricted user: {error}"));
    let introspector = target.driver().introspector();
    let shown = target.lists_unreadable();

    let relations = introspector
        .relations(session.as_mut(), &ns)
        .await
        .expect("relations");
    let listed = |name: &str| relations.iter().any(|relation| relation.name == name);
    assert!(listed("child"));
    assert_eq!(listed("secret"), shown, "{relations:?}");

    let columns = introspector
        .columns(session.as_mut(), &ns, &["child", "secret"])
        .await
        .expect("columns");
    assert!(columns.contains_key("child"));
    assert_eq!(columns.contains_key("secret"), shown, "{columns:?}");
    let details = introspector
        .details(session.as_mut(), &ns, "secret")
        .await
        .expect("details");
    assert_eq!(details.is_some(), shown);
    let references = introspector
        .references(session.as_mut(), &ns, "secret")
        .await
        .expect("references");
    assert_eq!(references.is_some(), shown, "{references:?}");
    let triggers = introspector
        .triggers(session.as_mut(), &ns, "secret")
        .await
        .expect("triggers");
    assert_eq!(triggers.is_some(), shown, "{triggers:?}");
    let properties = introspector
        .properties(session.as_mut(), &ns, "secret")
        .await
        .expect("properties");
    assert_eq!(properties.is_some(), shown, "{properties:?}");
    let sizes = introspector
        .table_sizes(session.as_mut(), &ns)
        .await
        .expect("table sizes");
    let child = introspector
        .properties(session.as_mut(), &ns, "child")
        .await
        .expect("properties")
        .expect("child exists");
    assert_eq!(sizes.get("child").copied(), child.size(), "{sizes:?}");
    let secret = properties.as_ref().and_then(RelationProperties::size);
    assert_eq!(sizes.get("secret").copied(), secret, "{sizes:?}");
    session.close().await.expect("close");
}

fn column<'a>(columns: &'a [ColumnInfo], name: &str) -> &'a ColumnInfo {
    columns
        .iter()
        .find(|column| column.name == name)
        .unwrap_or_else(|| panic!("{name} in {columns:?}"))
}

/// Length, precision, scale, what fills a column, a generated column and a collation, the same
/// from `details` and from `columns`.
pub async fn reads_column_details(target: &dyn MetaTarget) {
    let (mut session, introspector, ns) = open(target).await;
    let gauge = introspector
        .details(session.as_mut(), &ns, "gauge")
        .await
        .expect("details")
        .expect("gauge exists");
    let columns = &gauge.columns;
    let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "parent_code", "label", "price", "doubled"]);

    let id = column(columns, "id");
    assert_eq!(id.auto, Some(target.gauge_auto()));
    assert_eq!((id.default.as_deref(), &id.generated), (None, &None));
    let label = column(columns, "label");
    assert_eq!(
        label.collation.as_deref(),
        Some(target.label_collation().as_str())
    );
    let price = column(columns, "price");
    let doubled = column(columns, "doubled");
    if target.declares_sizes() {
        assert_eq!(column(columns, "parent_code").length, Some(20));
        assert_eq!(label.length, Some(30));
        assert_eq!((price.precision, price.scale), (Some(8), Some(3)));
    } else {
        for column in columns {
            assert_eq!(
                (column.length, column.precision, column.scale),
                (None, None, None),
                "{}",
                column.name
            );
        }
    }
    assert_eq!(
        (price.length, price.auto, &price.generated),
        (None, None, &None)
    );
    let generated = doubled.generated.as_ref().expect("doubled is generated");
    assert!(generated.stored);
    let expression = generated.expression.as_deref().expect("its expression");
    assert!(expression.contains("price"), "{expression}");
    assert_eq!((doubled.default.as_deref(), doubled.auto), (None, None));

    let child = introspector
        .details(session.as_mut(), &ns, "child")
        .await
        .expect("details")
        .expect("child exists");
    assert!(
        column(&child.columns, "id").auto.is_some(),
        "{:?}",
        child.columns
    );
    for name in ["parent_id", "name", "amount", "note"] {
        let column = column(&child.columns, name);
        assert_eq!((column.auto, &column.generated), (None, &None), "{name}");
    }
    if target.declares_sizes() {
        assert_eq!(column(&child.columns, "name").length, Some(40));
        let amount = column(&child.columns, "amount");
        assert_eq!((amount.precision, amount.scale), (Some(10), Some(2)));
    }

    let listed = introspector
        .columns(session.as_mut(), &ns, &["gauge", "child"])
        .await
        .expect("columns");
    assert_eq!(listed["gauge"], gauge.columns);
    assert_eq!(listed["child"], child.columns);
}

/// The method, sort order, `include` columns and `where` of an index.
pub async fn reads_index_details(target: &dyn MetaTarget) {
    let (mut session, introspector, ns) = open(target).await;
    let gauge = introspector
        .details(session.as_mut(), &ns, "gauge")
        .await
        .expect("details")
        .expect("gauge exists");
    let index = |name: &str| {
        gauge
            .indexes
            .iter()
            .find(|index| index.name == name)
            .unwrap_or_else(|| panic!("{name} in {:?}", gauge.indexes))
    };
    let sorted = index("gauge_label_desc");
    assert_eq!(sorted.columns, ["label", "price"]);
    assert_eq!(sorted.descending, [true, false]);
    assert_eq!(sorted.method, target.index_method());
    assert!(sorted.usable && sorted.include.is_empty());
    match (&sorted.predicate, target.partial_indexes()) {
        (Some(predicate), true) => assert!(predicate.contains("price"), "{predicate}"),
        (None, false) => {}
        (predicate, partial) => panic!("predicate {predicate:?}, partial indexes: {partial}"),
    }
    if target.included_columns() {
        let include = index("gauge_code_include");
        assert_eq!(include.columns, ["parent_code"]);
        assert_eq!(include.include, ["price"]);
        assert_eq!(include.descending, [false]);
    }
    for index in &gauge.indexes {
        assert_eq!(index.descending.len(), index.columns.len(), "{index:?}");
        assert!(index.usable, "{index:?}");
    }
}

fn foreign_key<'a>(keys: &'a [KeyInfo], name: &str) -> &'a KeyKind {
    &keys
        .iter()
        .find(|key| key.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("{name} in {keys:?}"))
        .kind
}

/// `ON DELETE`, `ON UPDATE`, deferring and checks of a foreign key.
pub async fn reads_foreign_key_rules(target: &dyn MetaTarget) {
    let (mut session, introspector, ns) = open(target).await;
    let gauge = introspector
        .details(session.as_mut(), &ns, "gauge")
        .await
        .expect("details")
        .expect("gauge exists");
    let (enforced_expected, validated_expected) = target.key_checks();
    match foreign_key(&gauge.keys, "gauge_parent_fk") {
        KeyKind::Foreign {
            namespace,
            relation,
            columns,
            on_delete,
            on_update,
            deferrable,
            enforced,
            validated,
        } => {
            assert_eq!(
                (namespace.as_str(), relation.as_str()),
                (ns.as_str(), "parent")
            );
            assert_eq!(columns, &["code"]);
            assert_eq!(
                (*on_delete, *on_update),
                (Some(FkAction::SetNull), Some(FkAction::Cascade))
            );
            let expected = target
                .deferrable_keys()
                .then_some(Deferrable::InitiallyDeferred);
            assert_eq!(*deferrable, expected);
            assert_eq!(
                (*enforced, *validated),
                (enforced_expected, validated_expected)
            );
        }
        other => panic!("gauge_parent_fk is {other:?}"),
    }
    let child = introspector
        .details(session.as_mut(), &ns, "child")
        .await
        .expect("details")
        .expect("child exists");
    match foreign_key(&child.keys, "child_parent_fk") {
        KeyKind::Foreign {
            on_delete,
            on_update,
            deferrable,
            ..
        } => {
            assert_eq!(*on_delete, Some(FkAction::Cascade));
            // Unsaid, MariaDB writes `RESTRICT`, the others `NO ACTION`.
            assert!(
                matches!(on_update, Some(FkAction::NoAction | FkAction::Restrict)),
                "{on_update:?}"
            );
            assert_eq!(*deferrable, None);
        }
        other => panic!("child_parent_fk is {other:?}"),
    }
}

/// The keys of other relations that point at `parent`, sorted by relation; none at `gauge`.
/// Keys of a target's [`MetaTarget::extra_relations`] are left out.
pub async fn reads_references(target: &dyn MetaTarget) {
    let (mut session, introspector, ns) = open(target).await;
    let extra: Vec<String> = target
        .extra_relations()
        .into_iter()
        .map(|r| r.name)
        .collect();
    let references: Vec<_> = introspector
        .references(session.as_mut(), &ns, "parent")
        .await
        .expect("references")
        .expect("parent exists")
        .into_iter()
        .filter(|r| !extra.contains(&r.relation))
        .collect();
    let found: Vec<String> = references
        .iter()
        .map(|r| {
            format!(
                "{}.{} {:?} ({}) -> ({})",
                r.namespace,
                r.relation,
                r.name,
                r.columns.join(", "),
                r.referenced.join(", ")
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            format!("{ns}.child Some(\"child_parent_fk\") (parent_id) -> (id)"),
            format!("{ns}.gauge Some(\"gauge_parent_fk\") (parent_code) -> (code)"),
        ]
    );
    assert_eq!(references[0].on_delete, Some(FkAction::Cascade));
    assert_eq!(
        (references[1].on_delete, references[1].on_update),
        (Some(FkAction::SetNull), Some(FkAction::Cascade))
    );
    let none = introspector
        .references(session.as_mut(), &ns, "gauge")
        .await
        .expect("references");
    assert_eq!(none, Some(Vec::new()));
    let missing = introspector
        .references(session.as_mut(), &ns, "no_such_table")
        .await
        .expect("references of a missing table");
    assert_eq!(missing, None);
}

/// `gauge_touch`: after update, on each row where the database has that, enabled, with its
/// definition; none on `parent`.
pub async fn reads_triggers(target: &dyn MetaTarget) {
    let (mut session, introspector, ns) = open(target).await;
    let triggers = introspector
        .triggers(session.as_mut(), &ns, "gauge")
        .await
        .expect("triggers")
        .expect("gauge exists");
    let [touch] = triggers.as_slice() else {
        panic!("one trigger on gauge: {triggers:?}");
    };
    assert_eq!(touch.name, "gauge_touch");
    assert_eq!(touch.timing, TriggerTiming::After);
    assert_eq!(touch.events, [TriggerEvent::Update]);
    assert_eq!(touch.row_level, target.row_level_triggers());
    assert!(touch.enabled);
    let definition = touch.definition.as_deref().expect("a definition");
    assert!(
        definition.to_lowercase().contains("gauge_touch"),
        "{definition}"
    );
    if let Some(function) = &touch.function {
        assert_eq!(function, &format!("{ns}.gauge_touch_fn"));
    }
    let none = introspector
        .triggers(session.as_mut(), &ns, "parent")
        .await
        .expect("triggers");
    assert_eq!(none, Some(Vec::new()));
    let missing = introspector
        .triggers(session.as_mut(), &ns, "no_such_table")
        .await
        .expect("triggers of a missing table");
    assert_eq!(missing, None);
}

/// Size, comment and limits of a table; a view has no size.
pub async fn reads_properties(target: &dyn MetaTarget) {
    let (mut session, introspector, ns) = open(target).await;
    let gauge = introspector
        .properties(session.as_mut(), &ns, "gauge")
        .await
        .expect("properties")
        .expect("gauge exists");
    let comment = target.has_comments().then_some("measured values");
    assert_eq!(gauge.comment.as_deref(), comment);
    if target.reports_sizes() {
        let total = gauge.total_bytes.expect("total bytes");
        let data = gauge.data_bytes.expect("data bytes");
        let index = gauge.index_bytes.expect("index bytes");
        assert!(total > 0 && total >= data && total >= index, "{gauge:?}");
    }
    assert_eq!(gauge.limits, target.owner_limits());
    let labels: Vec<&str> = gauge
        .extra
        .iter()
        .map(|(label, _)| label.as_str())
        .collect();
    let mut unique = labels.clone();
    unique.dedup();
    assert_eq!(labels, unique, "one value a label");

    let view = introspector
        .properties(session.as_mut(), &ns, "child_names")
        .await
        .expect("properties")
        .expect("child_names exists");
    assert_eq!(
        (view.total_bytes, view.data_bytes, view.index_bytes),
        (None, None, None)
    );
    let missing = introspector
        .properties(session.as_mut(), &ns, "no_such_table")
        .await
        .expect("properties of a missing table");
    assert_eq!(missing, None);
}

/// One read gives the sizes of the whole namespace, each the same three numbers as
/// `properties` of that relation; a relation without sizes (a view, a foreign table) is left out.
pub async fn reads_table_sizes(target: &dyn MetaTarget) {
    let (mut session, introspector, ns) = open(target).await;
    let sizes = introspector
        .table_sizes(session.as_mut(), &ns)
        .await
        .expect("table sizes");
    let relations = introspector
        .relations(session.as_mut(), &ns)
        .await
        .expect("relations");
    for relation in &relations {
        let properties = introspector
            .properties(session.as_mut(), &ns, &relation.name)
            .await
            .expect("properties")
            .unwrap_or_else(|| panic!("{} exists", relation.name));
        assert_eq!(
            sizes.get(&relation.name).copied(),
            properties.size(),
            "{} ({:?})",
            relation.name,
            relation.kind
        );
    }
    let unlisted: Vec<&String> = sizes
        .keys()
        .filter(|name| !relations.iter().any(|relation| &relation.name == *name))
        .collect();
    assert!(
        unlisted.is_empty(),
        "sizes of unlisted relations {unlisted:?}"
    );
    assert_eq!(
        sizes.contains_key("gauge"),
        target.reports_sizes(),
        "{sizes:?}"
    );
    assert!(!sizes.contains_key("child_names"), "a view has no size");

    let missing = introspector
        .table_sizes(session.as_mut(), "qd_no_such_namespace")
        .await
        .expect("sizes of a missing namespace");
    assert!(missing.is_empty(), "{missing:?}");
    session.close().await.expect("close");
}

/// A user with only `SELECT`: what the server keeps from it is named in `limits`, and the reads
/// still answer.
pub async fn restricted_user_sees_limits(target: &dyn MetaTarget) {
    let Some((config, secret)) = target.restricted() else {
        return;
    };
    prepare(target).await;
    let ns = target.namespace();
    let mut session = target
        .driver()
        .connect(&config, secret.as_ref())
        .await
        .unwrap_or_else(|error| panic!("connect as the restricted user: {error}"));
    let introspector = target.driver().introspector();
    let properties = introspector
        .properties(session.as_mut(), &ns, "gauge")
        .await
        .expect("properties")
        .expect("gauge is readable");
    assert_eq!(properties.limits, target.restricted_limits());
    let hidden = |limit| properties.limits.contains(&limit);

    let details = introspector
        .details(session.as_mut(), &ns, "gauge")
        .await
        .expect("details")
        .expect("gauge is readable");
    match foreign_key(&details.keys, "gauge_parent_fk") {
        KeyKind::Foreign { on_delete, .. } => {
            let expected =
                (!hidden(MetadataLimit::ForeignKeyRulesHidden)).then_some(FkAction::SetNull);
            assert_eq!(*on_delete, expected);
        }
        other => panic!("gauge_parent_fk is {other:?}"),
    }
    let generated = column(&details.columns, "doubled")
        .generated
        .clone()
        .expect("doubled is generated");
    assert_eq!(
        generated.expression.is_none(),
        hidden(MetadataLimit::DefinitionsHidden),
        "{generated:?}"
    );

    let details = introspector
        .details(session.as_mut(), &ns, "child")
        .await
        .expect("details")
        .expect("child is readable");
    // MariaDB leaves the check out.
    for key in &details.keys {
        if let KeyKind::Check { expression, .. } = &key.kind {
            let hidden = hidden(MetadataLimit::DefinitionsHidden);
            assert_eq!(expression.is_empty(), hidden, "{key:?}");
        }
    }

    let references = introspector
        .references(session.as_mut(), &ns, "parent")
        .await
        .expect("references")
        .expect("parent is readable");
    let relations: Vec<&str> = references.iter().map(|r| r.relation.as_str()).collect();
    assert_eq!(relations, ["child", "gauge"]);

    let triggers = introspector
        .triggers(session.as_mut(), &ns, "gauge")
        .await
        .expect("triggers")
        .expect("gauge is readable");
    if target.restricted_sees_triggers() {
        let [touch] = triggers.as_slice() else {
            panic!("one trigger on gauge: {triggers:?}");
        };
        assert_eq!(
            touch.definition.is_none(),
            hidden(MetadataLimit::DefinitionsHidden),
            "{touch:?}"
        );
    } else {
        assert!(triggers.is_empty(), "{triggers:?}");
    }
    session.close().await.expect("close");
}

fn primary_keys(columns: &[ColumnInfo]) -> Vec<(&str, bool)> {
    columns
        .iter()
        .map(|column| (column.name.as_str(), column.primary_key))
        .collect()
}

fn rank(kind: &KeyKind) -> u8 {
    match kind {
        KeyKind::Primary => 0,
        KeyKind::Unique => 1,
        KeyKind::Foreign { .. } => 2,
        KeyKind::Check { .. } => 3,
    }
}

fn assert_sorted(names: &[&str]) {
    assert!(names.is_sorted(), "not sorted by name: {names:?}");
}
