//! What Properties of a table tab says: its header and the rows of each part, as text, from what
//! the core reads. An empty cell is a value the database does not have; [`HIDDEN`] is one it keeps
//! from this account.

use qd_core::{
    ColumnInfo, DbKind, Deferrable, FkAction, IndexInfo, KeyInfo, KeyKind, MetadataLimit,
    Reference, RelationDetails, RelationKind, RelationProperties, TriggerEvent, TriggerInfo,
    TriggerTiming, Value,
};
use qd_store::PropertiesPart;
use rust_i18n::t;

use crate::result::count;
use crate::tree;

/// The parts, in the order the list shows them.
pub const PARTS: [PropertiesPart; 7] = [
    PropertiesPart::Columns,
    PropertiesPart::Constraints,
    PropertiesPart::ForeignKeys,
    PropertiesPart::References,
    PropertiesPart::Indexes,
    PropertiesPart::Triggers,
    PropertiesPart::Ddl,
];

pub const HIDDEN: &str = "—";
pub const YES: &str = "✓";

/// The rows of a part, for a read-only grid.
#[derive(Debug, Default, PartialEq)]
pub struct Listing {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    /// What a pick from the tree names, one per row: see [`key_id`] and [`reference_id`].
    pub ids: Vec<String>,
    /// Rows drawn in the secondary color: triggers that are off.
    pub dim: Vec<bool>,
    /// The table at the other end of a foreign key or a reference, one per row.
    pub targets: Vec<Option<Target>>,
    /// The `CREATE TRIGGER` under the grid, one per row; `None` where the part has none.
    pub definitions: Vec<Option<String>>,
}

/// Where `⌘↓` and a double-click in Foreign Keys and References go: the other table's tab, at
/// Properties; from a reference, at its Foreign Keys with the key picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub namespace: String,
    pub relation: String,
    pub key: Option<String>,
}

pub fn part_name(part: PropertiesPart) -> String {
    match part {
        PropertiesPart::Columns => t!("tree.columns"),
        PropertiesPart::Constraints => t!("tree.constraints"),
        PropertiesPart::ForeignKeys => t!("tree.foreign_keys"),
        PropertiesPart::References => t!("tree.references"),
        PropertiesPart::Indexes => t!("tree.indexes"),
        PropertiesPart::Triggers => t!("tree.triggers"),
        PropertiesPart::Ddl => t!("properties.ddl"),
    }
    .into_owned()
}

/// A table shows every part; a view its columns and its DDL, and the rest only when they hold
/// something, as the indexes of an indexed view (`count` is `None` until read).
pub fn shows(part: PropertiesPart, kind: RelationKind, count: Option<usize>) -> bool {
    match kind {
        RelationKind::Table | RelationKind::ForeignTable => true,
        RelationKind::View | RelationKind::MaterializedView => {
            matches!(part, PropertiesPart::Columns | PropertiesPart::Ddl)
                || count.is_some_and(|count| count > 0)
        }
    }
}

/// How a pick names a key: by its name, or as the tree shows a key without one.
pub fn key_id(key: &KeyInfo) -> String {
    tree::key_name(key).to_string()
}

/// How a pick names a reference: the table it comes from and the key's name.
pub fn reference_id(reference: &Reference) -> String {
    format!(
        "{}.{}:{}",
        reference.namespace,
        reference.relation,
        reference_key(reference)
    )
}

/// The key of the other table a reference is, as [`key_id`] names it there.
fn reference_key(reference: &Reference) -> String {
    match &reference.name {
        Some(name) => name.clone(),
        None => format!("({})", reference.columns.join(", ")),
    }
}

/// The header of Properties: `public.orders`, its kind, what the database says of its size and
/// the rest, and its comment.
#[derive(Debug, PartialEq)]
pub struct Header {
    pub title: String,
    pub kind: String,
    pub facts: String,
    /// Why a number is missing, for the tooltip of the facts.
    pub why: Option<String>,
    pub comment: Option<String>,
}

pub fn header(
    namespace: &str,
    relation: &str,
    kind: RelationKind,
    about: Option<&RelationProperties>,
    db: DbKind,
) -> Header {
    let kind_name = match kind {
        RelationKind::Table => t!("properties.kind.table"),
        RelationKind::View => t!("properties.kind.view"),
        RelationKind::MaterializedView => t!("properties.kind.materialized_view"),
        RelationKind::ForeignTable => t!("properties.kind.foreign_table"),
    }
    .into_owned();
    let mut facts = Vec::new();
    let mut why = Vec::new();
    if let Some(about) = about {
        match about.estimated_rows {
            Some(1) => facts.push(t!("properties.about_row").into_owned()),
            Some(rows) => {
                facts.push(t!("properties.about_rows", rows = count(rows as usize)).into_owned())
            }
            None => {
                facts.push(t!("properties.no_estimate").into_owned());
                if db.capabilities().estimate_needs_analyze {
                    let text = t!("properties.no_estimate_why", database = db.name());
                    why.push(text.into_owned());
                }
            }
        }
        match (about.total_bytes, about.data_bytes, about.index_bytes) {
            (Some(total), Some(data), Some(indexes)) => facts.push(
                t!(
                    "properties.size_split",
                    total = size(total),
                    data = size(data),
                    indexes = size(indexes)
                )
                .into_owned(),
            ),
            (Some(total), _, _) => {
                facts.push(t!("properties.size", total = size(total)).into_owned())
            }
            (None, _, _) => {
                facts.push(t!("properties.no_size").into_owned());
                if db.capabilities().sizes_need_build_option {
                    let text = t!("properties.no_size_why", database = db.name());
                    why.push(text.into_owned());
                }
            }
        }
        if let Some(created) = &about.created {
            facts.push(t!("properties.created", at = created).into_owned());
        }
        if let Some(modified) = &about.modified {
            facts.push(t!("properties.modified", at = modified).into_owned());
        }
        facts.extend(
            about
                .extra
                .iter()
                .map(|(label, value)| format!("{label} {value}")),
        );
    }
    Header {
        title: format!("{namespace}.{relation}"),
        kind: kind_name,
        facts: facts.join(" · "),
        why: (!why.is_empty()).then(|| why.join(" ")),
        comment: about
            .and_then(|about| about.comment.clone())
            .filter(|comment| !comment.trim().is_empty()),
    }
}

/// `312 MB`, `4.2 MB`, `48 KB`, `1.3 GB`.
pub fn size(bytes: u64) -> String {
    const KB: f64 = 1024.;
    let size = bytes as f64;
    let (value, unit) = if size < KB {
        return format!("{bytes} B");
    } else if size < KB * KB {
        (size / KB, "KB")
    } else if size < KB * KB * KB {
        (size / (KB * KB), "MB")
    } else {
        (size / (KB * KB * KB), "GB")
    };
    if value < 10. {
        let text = format!("{value:.1}");
        let text = text.strip_suffix(".0").unwrap_or(&text);
        format!("{text} {unit}")
    } else {
        format!("{value:.0} {unit}")
    }
}

/// The line with a lock over a part, for what the server keeps from this account.
pub fn limit_note(
    part: PropertiesPart,
    limits: &[MetadataLimit],
    product: &str,
    relation: &str,
) -> Option<String> {
    let has = |limit| limits.contains(&limit);
    match part {
        PropertiesPart::Triggers if has(MetadataLimit::TriggersNeedPrivilege) => Some(
            t!(
                "tree.triggers_hidden",
                product = product,
                relation = relation
            )
            .into_owned(),
        ),
        PropertiesPart::ForeignKeys | PropertiesPart::References
            if has(MetadataLimit::ForeignKeyRulesHidden) =>
        {
            Some(t!("properties.rules_hidden", product = product).into_owned())
        }
        PropertiesPart::Columns | PropertiesPart::Constraints | PropertiesPart::Triggers
            if has(MetadataLimit::DefinitionsHidden) =>
        {
            Some(t!("properties.definitions_hidden", product = product).into_owned())
        }
        _ => None,
    }
}

fn text(value: impl Into<String>) -> Value {
    Value::Text(value.into())
}

/// Empty text is a value the database does not have.
fn maybe(value: Option<&str>) -> Value {
    match value {
        Some(value) if !value.is_empty() => text(value),
        _ => Value::Null,
    }
}

pub(crate) fn yes(on: bool) -> Value {
    if on { text(YES) } else { Value::Null }
}

fn number(value: Option<u32>) -> Value {
    value.map_or(Value::Null, |value| Value::Int(value.into()))
}

fn headers(keys: &[&str]) -> Vec<String> {
    keys.iter()
        .map(|key| t!(format!("properties.column.{key}")).into_owned())
        .collect()
}

fn by_name<T>(items: &[T], name: impl Fn(&T) -> String) -> Vec<&T> {
    let mut sorted: Vec<&T> = items.iter().collect();
    sorted.sort_by_cached_key(|item| name(item).to_lowercase());
    sorted
}

/// Columns, in the table's order.
pub fn columns(details: &RelationDetails, db: DbKind, limits: &[MetadataLimit]) -> Listing {
    let foreign: Vec<&str> = details
        .keys
        .iter()
        .filter(|key| matches!(key.kind, KeyKind::Foreign { .. }))
        .flat_map(|key| key.columns.iter().map(String::as_str))
        .collect();
    let hidden = limits.contains(&MetadataLimit::DefinitionsHidden);
    let mut listing = Listing {
        columns: headers(&[
            "name",
            "key",
            "type",
            "length",
            "precision",
            "scale",
            "not_null",
            "auto",
            "generated",
            "default",
            "collation",
            "comment",
        ]),
        ..Listing::default()
    };
    for column in &details.columns {
        let key = match (column.primary_key, foreign.contains(&column.name.as_str())) {
            (true, true) => "PK, FK",
            (true, false) => "PK",
            (false, true) => "FK",
            (false, false) => "",
        };
        listing.push(
            column.name.clone(),
            vec![
                text(&column.name),
                maybe(Some(key)),
                text(&column.type_name),
                number(column.length),
                number(column.precision),
                column
                    .scale
                    .map_or(Value::Null, |scale| Value::Int(scale.into())),
                yes(!column.nullable),
                maybe(auto_text(column, db)),
                generated_text(column, hidden),
                maybe(column.default.as_deref()),
                maybe(column.collation.as_deref()),
                maybe(column.comment.as_deref()),
            ],
        );
    }
    listing
}

fn auto_text(column: &ColumnInfo, db: DbKind) -> Option<&'static str> {
    column.auto.map(|auto| qd_sql::auto_word(auto, db))
}

/// `stored: subtotal - discount`, `virtual: …`; the expression may be kept from the account.
fn generated_text(column: &ColumnInfo, hidden: bool) -> Value {
    let Some(generated) = &column.generated else {
        return Value::Null;
    };
    let how = if generated.stored {
        "stored"
    } else {
        "virtual"
    };
    match &generated.expression {
        Some(expression) => text(format!("{how}: {expression}")),
        None if hidden => text(format!("{how}: {HIDDEN}")),
        None => text(how),
    }
}

/// Whether the server checks a key, in the app's words.
fn status(enforced: Option<bool>, validated: Option<bool>, db: DbKind) -> Value {
    let mut words = Vec::new();
    if enforced == Some(false) {
        words.push(if db.capabilities().unenforced_is_disabled {
            t!("tree.disabled")
        } else {
            t!("tree.not_enforced")
        });
    }
    if validated == Some(false) {
        words.push(t!("tree.not_validated"));
    }
    if words.is_empty() {
        Value::Null
    } else {
        text(words.join(", "))
    }
}

/// Primary key, unique and check constraints, by name.
pub fn constraints(details: &RelationDetails, db: DbKind, limits: &[MetadataLimit]) -> Listing {
    let hidden = limits.contains(&MetadataLimit::DefinitionsHidden);
    let mut listing = Listing {
        columns: headers(&[
            "name",
            "type",
            "columns",
            "definition",
            "deferrable",
            "status",
        ]),
        ..Listing::default()
    };
    let keys: Vec<&KeyInfo> = details
        .keys
        .iter()
        .filter(|key| !matches!(key.kind, KeyKind::Foreign { .. }))
        .collect();
    for key in by_name(&keys, |key| key_id(key)) {
        let (kind, definition, state) = match &key.kind {
            KeyKind::Primary => ("primary key", Value::Null, Value::Null),
            KeyKind::Unique => ("unique", Value::Null, Value::Null),
            KeyKind::Check {
                expression,
                enforced,
                validated,
            } => (
                "check",
                match expression.as_str() {
                    "" if hidden => text(HIDDEN),
                    expression => maybe(Some(expression)),
                },
                status(*enforced, *validated, db),
            ),
            KeyKind::Foreign { .. } => unreachable!("filtered out"),
        };
        listing.push(
            key_id(key),
            vec![
                text(key_id(key)),
                text(kind),
                maybe(Some(&key.columns.join(", "))),
                definition,
                Value::Null,
                state,
            ],
        );
    }
    listing
}

fn rule(action: Option<FkAction>, hidden: bool) -> Value {
    match action {
        Some(action) => text(rule_word(action)),
        None if hidden => text(HIDDEN),
        None => Value::Null,
    }
}

fn rule_word(action: FkAction) -> &'static str {
    match action {
        FkAction::NoAction => "no action",
        FkAction::Restrict => "restrict",
        FkAction::Cascade => "cascade",
        FkAction::SetNull => "set null",
        FkAction::SetDefault => "set default",
    }
}

/// The foreign keys of the table, by name; References names the table each points at.
pub fn foreign_keys(details: &RelationDetails, db: DbKind, limits: &[MetadataLimit]) -> Listing {
    let hidden = limits.contains(&MetadataLimit::ForeignKeyRulesHidden);
    let mut listing = Listing {
        columns: headers(&[
            "name",
            "columns",
            "references",
            "referenced_columns",
            "on_delete",
            "on_update",
            "deferrable",
            "status",
        ]),
        ..Listing::default()
    };
    let keys: Vec<&KeyInfo> = details
        .keys
        .iter()
        .filter(|key| matches!(key.kind, KeyKind::Foreign { .. }))
        .collect();
    for key in by_name(&keys, |key| key_id(key)) {
        let KeyKind::Foreign {
            namespace,
            relation,
            columns,
            on_delete,
            on_update,
            deferrable,
            enforced,
            validated,
        } = &key.kind
        else {
            unreachable!("filtered");
        };
        let deferrable = match deferrable {
            Some(Deferrable::InitiallyImmediate) => text("deferrable"),
            Some(Deferrable::InitiallyDeferred) => text("initially deferred"),
            None => Value::Null,
        };
        listing.push(
            key_id(key),
            vec![
                text(key_id(key)),
                maybe(Some(&key.columns.join(", "))),
                text(format!("{namespace}.{relation}")),
                maybe(Some(&columns.join(", "))),
                rule(*on_delete, hidden),
                rule(*on_update, hidden),
                deferrable,
                status(*enforced, *validated, db),
            ],
        );
        *listing.targets.last_mut().expect("pushed") = Some(Target {
            namespace: namespace.clone(),
            relation: relation.clone(),
            key: None,
        });
    }
    listing
}

/// Foreign keys of other tables that point at this one, by table then name.
pub fn references(references: &[Reference], limits: &[MetadataLimit]) -> Listing {
    let hidden = limits.contains(&MetadataLimit::ForeignKeyRulesHidden);
    let mut listing = Listing {
        columns: headers(&[
            "table",
            "name",
            "columns",
            "referenced_columns",
            "on_delete",
            "on_update",
        ]),
        ..Listing::default()
    };
    for reference in by_name(references, |reference| {
        format!(
            "{}.{}\u{0}{}",
            reference.namespace,
            reference.relation,
            reference_key(reference)
        )
    }) {
        listing.push(
            reference_id(reference),
            vec![
                text(format!("{}.{}", reference.namespace, reference.relation)),
                maybe(reference.name.as_deref()),
                maybe(Some(&reference.columns.join(", "))),
                maybe(Some(&reference.referenced.join(", "))),
                rule(reference.on_delete, hidden),
                rule(reference.on_update, hidden),
            ],
        );
        *listing.targets.last_mut().expect("pushed") = Some(Target {
            namespace: reference.namespace.clone(),
            relation: reference.relation.clone(),
            key: Some(reference_key(reference)),
        });
    }
    listing
}

/// The indexes, by name.
pub fn indexes(details: &RelationDetails) -> Listing {
    let mut listing = Listing {
        columns: headers(&[
            "name", "method", "columns", "include", "unique", "where", "status",
        ]),
        ..Listing::default()
    };
    for index in by_name(&details.indexes, |index| index.name.clone()) {
        let unique = if index.primary {
            text("primary")
        } else {
            yes(index.unique)
        };
        listing.push(
            index.name.clone(),
            vec![
                text(&index.name),
                maybe(index.method.as_deref()),
                maybe(Some(&index_columns(index))),
                maybe(Some(&index.include.join(", "))),
                unique,
                maybe(index.predicate.as_deref()),
                if index.usable {
                    Value::Null
                } else {
                    text(t!("properties.not_usable"))
                },
            ],
        );
    }
    listing
}

/// `customer_id, placed_at desc`.
fn index_columns(index: &IndexInfo) -> String {
    index
        .columns
        .iter()
        .enumerate()
        .map(|(ix, column)| {
            if index.descending.get(ix) == Some(&true) {
                format!("{column} desc")
            } else {
                column.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The triggers, by name; one that is off is dim, and each keeps its definition for under the grid.
pub fn triggers(triggers: &[TriggerInfo]) -> Listing {
    let mut listing = Listing {
        columns: headers(&["name", "timing", "events", "level", "enabled", "function"]),
        ..Listing::default()
    };
    for trigger in by_name(triggers, |trigger| trigger.name.clone()) {
        let timing = match trigger.timing {
            TriggerTiming::Before => "before",
            TriggerTiming::After => "after",
            TriggerTiming::InsteadOf => "instead of",
        };
        let events: Vec<&str> = trigger
            .events
            .iter()
            .map(|event| match event {
                TriggerEvent::Insert => "insert",
                TriggerEvent::Update => "update",
                TriggerEvent::Delete => "delete",
                TriggerEvent::Truncate => "truncate",
            })
            .collect();
        listing.push(
            trigger.name.clone(),
            vec![
                text(&trigger.name),
                text(timing),
                text(events.join(", ")),
                text(if trigger.row_level {
                    "row"
                } else {
                    "statement"
                }),
                if trigger.enabled {
                    text(YES)
                } else {
                    text(t!("tree.disabled"))
                },
                maybe(trigger.function.as_deref()),
            ],
        );
        *listing.dim.last_mut().expect("pushed") = !trigger.enabled;
        *listing.definitions.last_mut().expect("pushed") = Some(
            trigger
                .definition
                .clone()
                .unwrap_or_else(|| HIDDEN.to_owned()),
        );
    }
    listing
}

impl Listing {
    fn push(&mut self, id: String, row: Vec<Value>) {
        self.ids.push(id);
        self.rows.push(row);
        self.dim.push(false);
        self.targets.push(None);
        self.definitions.push(None);
    }

    /// The row a pick from the tree names.
    pub fn row_of(&self, id: &str) -> Option<usize> {
        self.ids.iter().position(|row| row == id)
    }
}

#[cfg(test)]
mod tests {
    use qd_core::{AutoKind, Generated};

    use super::*;

    fn column(name: &str, type_name: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.to_owned(),
            type_name: type_name.to_owned(),
            nullable: true,
            ..ColumnInfo::default()
        }
    }

    fn foreign(name: &str, columns: &[&str], to: &str) -> KeyInfo {
        KeyInfo {
            name: Some(name.to_owned()),
            kind: KeyKind::Foreign {
                namespace: "public".to_owned(),
                relation: to.to_owned(),
                columns: vec!["id".to_owned()],
                on_delete: Some(FkAction::Restrict),
                on_update: None,
                deferrable: None,
                enforced: None,
                validated: None,
            },
            columns: columns.iter().map(|c| (*c).to_owned()).collect(),
        }
    }

    fn cells(row: &[Value]) -> Vec<String> {
        row.iter()
            .map(|value| match value {
                Value::Null => String::new(),
                Value::Text(text) => text.clone(),
                Value::Int(n) => n.to_string(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    fn orders() -> RelationDetails {
        let mut id = column("id", "bigint");
        id.nullable = false;
        id.primary_key = true;
        id.auto = Some(AutoKind::Identity { always: true });
        let mut customer = column("customer_id", "bigint");
        customer.nullable = false;
        let mut currency = column("currency", "char(3)");
        currency.length = Some(3);
        currency.default = Some("'USD'::bpchar".to_owned());
        currency.comment = Some("ISO 4217 code".to_owned());
        let mut total = column("total", "numeric(12,2)");
        total.precision = Some(12);
        total.scale = Some(2);
        total.generated = Some(Generated {
            expression: Some("subtotal - discount".to_owned()),
            stored: true,
        });
        RelationDetails {
            columns: vec![id, customer, currency, total],
            indexes: vec![
                IndexInfo {
                    name: "orders_pkey".to_owned(),
                    columns: vec!["id".to_owned()],
                    unique: true,
                    primary: true,
                    method: Some("btree".to_owned()),
                    usable: true,
                    ..IndexInfo::default()
                },
                IndexInfo {
                    name: "orders_customer_placed_key".to_owned(),
                    columns: vec!["customer_id".to_owned(), "placed_at".to_owned()],
                    descending: vec![false, true],
                    include: vec!["total".to_owned()],
                    unique: true,
                    method: Some("btree".to_owned()),
                    predicate: Some("(status <> 'refunded'::text)".to_owned()),
                    usable: false,
                    ..IndexInfo::default()
                },
            ],
            keys: vec![
                KeyInfo {
                    name: Some("orders_pkey".to_owned()),
                    kind: KeyKind::Primary,
                    columns: vec!["id".to_owned()],
                },
                KeyInfo {
                    name: Some("orders_total_check".to_owned()),
                    kind: KeyKind::Check {
                        expression: "(total >= 0)".to_owned(),
                        enforced: Some(true),
                        validated: Some(false),
                    },
                    columns: Vec::new(),
                },
                foreign("orders_customer_id_fkey", &["customer_id"], "customers"),
            ],
        }
    }

    #[test]
    fn columns_say_what_each_column_is_in_order() {
        let listing = columns(&orders(), DbKind::Postgres, &[]);
        assert_eq!(
            listing.columns,
            [
                "Name",
                "Key",
                "Type",
                "Length",
                "Precision",
                "Scale",
                "Not Null",
                "Auto",
                "Generated",
                "Default",
                "Collation",
                "Comment"
            ]
        );
        assert_eq!(
            cells(&listing.rows[0]),
            [
                "id",
                "PK",
                "bigint",
                "",
                "",
                "",
                YES,
                "identity, always",
                "",
                "",
                "",
                ""
            ]
        );
        assert_eq!(cells(&listing.rows[1])[1], "FK");
        assert_eq!(
            cells(&listing.rows[2]),
            [
                "currency",
                "",
                "char(3)",
                "3",
                "",
                "",
                "",
                "",
                "",
                "'USD'::bpchar",
                "",
                "ISO 4217 code"
            ]
        );
        assert_eq!(cells(&listing.rows[3])[3..6], ["", "12", "2"]);
        assert_eq!(cells(&listing.rows[3])[8], "stored: subtotal - discount");
        assert_eq!(listing.ids, ["id", "customer_id", "currency", "total"]);
        assert_eq!(listing.row_of("currency"), Some(2));
    }

    #[test]
    fn identity_and_auto_increment_take_each_databases_words() {
        let mut column = column("id", "int");
        column.auto = Some(AutoKind::Identity { always: false });
        assert_eq!(auto_text(&column, DbKind::SqlServer), Some("identity"));
        assert_eq!(
            auto_text(&column, DbKind::Postgres),
            Some("identity, by default")
        );
        column.auto = Some(AutoKind::AutoIncrement);
        assert_eq!(auto_text(&column, DbKind::MySql), Some("auto_increment"));
        assert_eq!(auto_text(&column, DbKind::Sqlite), Some("autoincrement"));
        column.auto = None;
        assert_eq!(auto_text(&column, DbKind::Sqlite), None);
    }

    #[test]
    fn a_hidden_generation_expression_shows_the_dash() {
        let mut details = orders();
        details.columns[3].generated = Some(Generated {
            expression: None,
            stored: false,
        });
        let hidden = columns(
            &details,
            DbKind::SqlServer,
            &[MetadataLimit::DefinitionsHidden],
        );
        assert_eq!(cells(&hidden.rows[3])[8], format!("virtual: {HIDDEN}"));
        let plain = columns(&details, DbKind::SqlServer, &[]);
        assert_eq!(cells(&plain.rows[3])[8], "virtual");
    }

    #[test]
    fn constraints_leave_foreign_keys_out_and_go_by_name() {
        let listing = constraints(&orders(), DbKind::Postgres, &[]);
        assert_eq!(
            listing
                .rows
                .iter()
                .map(|row| cells(row))
                .collect::<Vec<_>>(),
            [
                vec!["orders_pkey", "primary key", "id", "", "", ""],
                vec![
                    "orders_total_check",
                    "check",
                    "",
                    "(total >= 0)",
                    "",
                    "not validated"
                ],
            ]
        );
    }

    #[test]
    fn a_hidden_check_shows_the_dash_and_sql_server_says_disabled() {
        let mut details = orders();
        details.keys[1].kind = KeyKind::Check {
            expression: String::new(),
            enforced: Some(false),
            validated: Some(false),
        };
        let listing = constraints(
            &details,
            DbKind::SqlServer,
            &[MetadataLimit::DefinitionsHidden],
        );
        assert_eq!(
            cells(&listing.rows[1])[3..],
            [HIDDEN, "", "disabled, not validated"]
        );
        let postgres = constraints(&details, DbKind::Postgres, &[]);
        assert_eq!(
            cells(&postgres.rows[1])[3..],
            ["", "", "not enforced, not validated"]
        );
    }

    #[test]
    fn foreign_keys_name_the_other_table_and_hidden_rules_show_the_dash() {
        let mut details = orders();
        details
            .keys
            .push(foreign("orders_address_fkey", &["address_id"], "addresses"));
        let listing = foreign_keys(&details, DbKind::Postgres, &[]);
        assert_eq!(
            cells(&listing.rows[1]),
            [
                "orders_customer_id_fkey",
                "customer_id",
                "public.customers",
                "id",
                "restrict",
                "",
                "",
                ""
            ]
        );
        assert_eq!(
            listing.targets[0],
            Some(Target {
                namespace: "public".to_owned(),
                relation: "addresses".to_owned(),
                key: None
            })
        );
        let hidden = foreign_keys(
            &details,
            DbKind::MySql,
            &[MetadataLimit::ForeignKeyRulesHidden],
        );
        assert_eq!(cells(&hidden.rows[1])[4..6], ["restrict", HIDDEN]);
    }

    #[test]
    fn references_go_by_table_and_lead_to_the_key_in_the_other_table() {
        let reference = |relation: &str, name: Option<&str>| Reference {
            name: name.map(str::to_owned),
            namespace: "public".to_owned(),
            relation: relation.to_owned(),
            columns: vec!["order_id".to_owned()],
            referenced: vec!["id".to_owned()],
            on_delete: Some(FkAction::Cascade),
            on_update: None,
        };
        let listing = references(
            &[
                reference("payments", Some("payments_order_id_fkey")),
                reference("order_items", None),
            ],
            &[],
        );
        assert_eq!(
            cells(&listing.rows[0]),
            ["public.order_items", "", "order_id", "id", "cascade", ""]
        );
        assert_eq!(
            listing.targets[0].as_ref().and_then(|t| t.key.clone()),
            Some("(order_id)".to_owned())
        );
        assert_eq!(
            listing.ids[1],
            "public.payments:payments_order_id_fkey".to_owned()
        );
        // The key a reference leads to is named as Foreign Keys of the other table names it.
        let other = foreign("payments_order_id_fkey", &["order_id"], "orders");
        assert_eq!(
            listing.targets[1].as_ref().and_then(|t| t.key.clone()),
            Some(key_id(&other))
        );
    }

    #[test]
    fn indexes_mark_descending_columns_the_primary_key_and_unusable_ones() {
        let listing = indexes(&orders());
        assert_eq!(
            listing
                .rows
                .iter()
                .map(|row| cells(row))
                .collect::<Vec<_>>(),
            [
                vec![
                    "orders_customer_placed_key",
                    "btree",
                    "customer_id, placed_at desc",
                    "total",
                    YES,
                    "(status <> 'refunded'::text)",
                    "not usable"
                ],
                vec!["orders_pkey", "btree", "id", "", "primary", "", ""],
            ]
        );
    }

    #[test]
    fn triggers_that_are_off_are_dim_and_keep_their_definition() {
        let trigger = |name: &str, enabled: bool, definition: Option<&str>| TriggerInfo {
            name: name.to_owned(),
            timing: TriggerTiming::After,
            events: vec![
                TriggerEvent::Insert,
                TriggerEvent::Update,
                TriggerEvent::Delete,
            ],
            row_level: true,
            enabled,
            definition: definition.map(str::to_owned),
            function: Some("public.audit_row".to_owned()),
        };
        let listing = triggers(&[
            trigger("orders_touch", true, Some("CREATE TRIGGER orders_touch …")),
            trigger("orders_audit", false, None),
        ]);
        assert_eq!(
            cells(&listing.rows[0]),
            [
                "orders_audit",
                "after",
                "insert, update, delete",
                "row",
                "disabled",
                "public.audit_row"
            ]
        );
        assert_eq!(listing.dim, [true, false]);
        assert_eq!(
            listing.definitions,
            [
                Some(HIDDEN.to_owned()),
                Some("CREATE TRIGGER orders_touch …".to_owned())
            ]
        );
    }

    #[test]
    fn the_header_says_what_the_database_said_and_what_it_did_not() {
        let about = RelationProperties {
            estimated_rows: Some(1_204_331),
            total_bytes: Some(312 * 1024 * 1024),
            data_bytes: Some(248 * 1024 * 1024),
            index_bytes: Some(64 * 1024 * 1024),
            comment: Some("Orders placed in the shop.".to_owned()),
            extra: vec![
                ("Owner".to_owned(), "qd".to_owned()),
                ("Tablespace".to_owned(), "pg_default".to_owned()),
            ],
            ..RelationProperties::default()
        };
        let header = header(
            "public",
            "orders",
            RelationKind::Table,
            Some(&about),
            DbKind::Postgres,
        );
        assert_eq!(header.title, "public.orders");
        assert_eq!(header.kind, "Table");
        assert_eq!(
            header.facts,
            "About 1,204,331 rows · 312 MB in all: 248 MB data, 64 MB indexes · Owner qd · \
             Tablespace pg_default"
        );
        assert_eq!(
            header.comment.as_deref(),
            Some("Orders placed in the shop.")
        );
        assert_eq!(header.why, None);

        let sqlite = super::header(
            "main",
            "orders",
            RelationKind::Table,
            Some(&RelationProperties::default()),
            DbKind::Sqlite,
        );
        assert_eq!(sqlite.facts, "No row estimate · Size not available");
        assert!(sqlite.why.is_some());
    }

    #[test]
    fn sizes_read_in_the_largest_unit() {
        assert_eq!(size(512), "512 B");
        assert_eq!(size(48 * 1024), "48 KB");
        assert_eq!(size(4 * 1024 * 1024 + 200 * 1024), "4.2 MB");
        assert_eq!(size(8 * 1024), "8 KB");
        assert_eq!(size(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
    }

    #[test]
    fn views_show_columns_and_ddl_and_the_rest_only_when_not_empty() {
        let view = RelationKind::View;
        assert!(shows(PropertiesPart::Columns, view, Some(0)));
        assert!(shows(PropertiesPart::Ddl, view, None));
        assert!(!shows(PropertiesPart::Indexes, view, Some(0)));
        assert!(!shows(PropertiesPart::Triggers, view, None));
        assert!(shows(PropertiesPart::Indexes, view, Some(1)));
        assert!(shows(
            PropertiesPart::Triggers,
            RelationKind::Table,
            Some(0)
        ));
    }

    #[test]
    fn locks_name_what_the_account_cannot_see() {
        let limits = [
            MetadataLimit::TriggersNeedPrivilege,
            MetadataLimit::ForeignKeyRulesHidden,
        ];
        assert_eq!(
            limit_note(PropertiesPart::Triggers, &limits, "MySQL", "customers").as_deref(),
            Some(
                "MySQL lists triggers only to accounts with the TRIGGER privilege on customers. \
                 This account does not have it."
            )
        );
        assert_eq!(
            limit_note(PropertiesPart::References, &limits, "MariaDB", "orders").as_deref(),
            Some("MariaDB hides the ON DELETE and ON UPDATE rules from this account.")
        );
        assert_eq!(
            limit_note(PropertiesPart::Indexes, &limits, "MariaDB", "orders"),
            None
        );
    }

    #[test]
    fn what_it_says_of_each_database() {
        let autos = [
            AutoKind::Identity { always: true },
            AutoKind::Identity { always: false },
            AutoKind::Serial,
            AutoKind::AutoIncrement,
            AutoKind::RowId,
        ];
        let mut said = String::new();
        for db in DbKind::ALL {
            said.push_str(&format!("{db:?}\n"));
            for auto in autos {
                let mut id = column("id", "int");
                id.auto = Some(auto);
                said.push_str(&format!("  {auto:?}: {:?}\n", auto_text(&id, db)));
            }
            for (enforced, validated) in [
                (None, None),
                (Some(false), None),
                (Some(true), Some(false)),
                (Some(false), Some(false)),
            ] {
                let words = cells(&[status(enforced, validated, db)]);
                said.push_str(&format!("  {enforced:?} {validated:?}: {}\n", words[0]));
            }
            let about = RelationProperties::default();
            let header = header("a", "t", RelationKind::Table, Some(&about), db);
            said.push_str(&format!("  {}\n  {:?}\n", header.facts, header.why));
        }
        insta::assert_snapshot!(said);
    }
}
