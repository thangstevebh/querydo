//! The statement of a Visual canvas, word for word on each database, and what keeps a canvas from
//! one.

use qd_core::{ColumnInfo, DbKind, IndexInfo, KeyInfo, KeyKind, RelationDetails, ServerInfo};
use qd_sql::visual::{
    AliasProblem, ColumnRef, Condition, ConditionAt, Field, FieldValue, Group, Grouping, Join,
    JoinKind, Op, Operand, OutputColumn, Owner, Place, Problem, ProblemKind, Query, Sort, Source,
    SourceBody, SourceColumn, SourceId, Spot, Step, Table, Target, Test, ValueKind, ValueProblem,
    Warning, WarningKind, check_alias, drift, is_auto, next_alias, output_columns, problems,
    rename_alias, sql, unique_keys, value_kind, warnings,
};
use qd_sql::{Dialect, ReadCheck, classify};

const ALL: [Dialect; 5] = [
    Dialect::Postgres,
    Dialect::MySql,
    Dialect::MariaDb,
    Dialect::Sqlite,
    Dialect::SqlServer,
];

const OI: u32 = 1;
const P: u32 = 2;
const O: u32 = 3;
const C: u32 = 4;
const PA: u32 = 5;

fn target(dialect: Dialect) -> Target {
    let version = match dialect {
        Dialect::Postgres => (18, 1),
        Dialect::MySql => (8, 4),
        Dialect::MariaDb => (11, 8),
        Dialect::Sqlite => (3, 54),
        Dialect::SqlServer => (16, 0),
    };
    Target {
        dialect,
        version: Some(version),
        default_namespace: namespace(dialect).to_owned(),
    }
}

fn namespace(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::Postgres => "public",
        Dialect::MySql | Dialect::MariaDb => "shop",
        Dialect::Sqlite => "main",
        Dialect::SqlServer => "dbo",
    }
}

#[derive(Clone, Copy)]
enum T {
    Int,
    Big,
    Dec,
    Text,
    Date,
    Stamp,
    Instant,
    Bool,
    /// SQL Server `datetime`.
    Old,
}

fn type_name(t: T, dialect: Dialect) -> &'static str {
    use Dialect::*;
    match (t, dialect) {
        (T::Int, Postgres) => "integer",
        (T::Int, Sqlite) => "INTEGER",
        (T::Int, _) => "int",
        (T::Big, Sqlite) => "INTEGER",
        (T::Big, _) => "bigint",
        (T::Dec, Postgres) => "numeric(12,2)",
        (T::Dec, Sqlite) => "NUMERIC",
        (T::Dec, _) => "decimal(12,2)",
        (T::Text, Postgres) => "text",
        (T::Text, MySql | MariaDb) => "varchar(100)",
        (T::Text, Sqlite) => "TEXT",
        (T::Text, SqlServer) => "nvarchar(100)",
        (T::Date, Sqlite) => "DATE",
        (T::Date, _) => "date",
        (T::Stamp, Postgres) => "timestamp without time zone",
        (T::Stamp, MySql | MariaDb) => "datetime",
        (T::Stamp, Sqlite) => "DATETIME",
        (T::Stamp, SqlServer) => "datetime2",
        (T::Instant, Postgres) => "timestamp with time zone",
        (T::Instant, MySql | MariaDb) => "timestamp",
        (T::Instant, Sqlite) => "TIMESTAMP",
        (T::Instant, SqlServer) => "datetimeoffset",
        (T::Bool, Postgres) => "boolean",
        (T::Bool, MySql | MariaDb) => "tinyint(1)",
        (T::Bool, Sqlite) => "BOOLEAN",
        (T::Bool, SqlServer) => "bit",
        (T::Old, SqlServer) => "datetime",
        (T::Old, _) => type_name(T::Stamp, dialect),
    }
}

fn table(dialect: Dialect, name: &str, columns: &[(&str, T)], keys: &[&[&str]]) -> Table {
    Table {
        namespace: namespace(dialect).to_owned(),
        name: name.to_owned(),
        columns: columns
            .iter()
            .map(|(name, t)| SourceColumn {
                name: (*name).to_owned(),
                type_name: type_name(*t, dialect).to_owned(),
            })
            .collect(),
        unique_keys: keys
            .iter()
            .map(|key| key.iter().map(|column| (*column).to_owned()).collect())
            .collect(),
        missing: false,
    }
}

fn customers(dialect: Dialect) -> Table {
    table(
        dialect,
        "customers",
        &[
            ("id", T::Int),
            ("name", T::Text),
            ("country", T::Text),
            ("status", T::Text),
            ("created_at", T::Stamp),
            ("vip", T::Bool),
        ],
        &[&["id"]],
    )
}

fn orders(dialect: Dialect) -> Table {
    table(
        dialect,
        "orders",
        &[
            ("id", T::Int),
            ("customer_id", T::Int),
            ("created_at", T::Stamp),
            ("paid_at", T::Instant),
            ("due", T::Date),
            ("logged_at", T::Old),
            ("status", T::Text),
            ("total", T::Dec),
            ("lines", T::Big),
        ],
        &[&["id"]],
    )
}

fn order_items(dialect: Dialect) -> Table {
    table(
        dialect,
        "order_items",
        &[
            ("id", T::Int),
            ("order_id", T::Int),
            ("product_id", T::Int),
            ("quantity", T::Int),
            ("price", T::Dec),
        ],
        &[&["id"], &["order_id", "product_id"]],
    )
}

fn products(dialect: Dialect) -> Table {
    table(
        dialect,
        "products",
        &[
            ("id", T::Int),
            ("name", T::Text),
            ("category", T::Text),
            ("price", T::Dec),
        ],
        &[&["id"]],
    )
}

fn payments(dialect: Dialect) -> Table {
    table(
        dialect,
        "payments",
        &[
            ("id", T::Int),
            ("order_id", T::Int),
            ("status", T::Text),
            ("amount", T::Dec),
        ],
        &[&["id"]],
    )
}

fn source(id: u32, alias: &str, table: Table) -> Source {
    Source {
        id: SourceId(id),
        alias: alias.to_owned(),
        body: SourceBody::Table(table),
    }
}

fn subquery(id: u32, alias: &str, query: Query) -> Source {
    Source {
        id: SourceId(id),
        alias: alias.to_owned(),
        body: SourceBody::Subquery(Box::new(query)),
    }
}

fn col(source: u32, column: &str) -> ColumnRef {
    ColumnRef {
        source: SourceId(source),
        column: column.to_owned(),
    }
}

fn value(text: &str) -> Operand {
    Operand::Value(text.to_owned())
}

fn column(source: u32, name: &str) -> Operand {
    Operand::Column(col(source, name))
}

fn test(source: u32, name: &str, test: Test) -> Condition {
    Condition::Test {
        column: col(source, name),
        test,
    }
}

fn compare(op: Op, right: Operand) -> Test {
    Test::Compare { op, right }
}

fn eq(source: u32, name: &str, right: Operand) -> Condition {
    test(source, name, compare(Op::Eq, right))
}

fn join(source: u32, kind: JoinKind, items: Vec<Condition>) -> Join {
    Join {
        source: SourceId(source),
        kind,
        on: Group::all(items),
    }
}

fn show(source: u32, name: &str) -> Field {
    Field {
        value: FieldValue::Column(col(source, name)),
        name: String::new(),
        show: true,
        sort: None,
        group: Grouping::None,
        filter: None,
    }
}

fn hidden(source: u32, name: &str) -> Field {
    Field {
        show: false,
        ..show(source, name)
    }
}

fn computed(text: &str, name: &str) -> Field {
    Field {
        value: FieldValue::Expression(text.to_owned()),
        name: name.to_owned(),
        ..show(0, "")
    }
}

fn grouped(field: Field, group: Grouping) -> Field {
    Field { group, ..field }
}

fn named(field: Field, name: &str) -> Field {
    Field {
        name: name.to_owned(),
        ..field
    }
}

fn sorted(field: Field, rank: u32, descending: bool) -> Field {
    Field {
        sort: Some(Sort { descending, rank }),
        ..field
    }
}

fn filtered(field: Field, filter: Test) -> Field {
    Field {
        filter: Some(filter),
        ..field
    }
}

fn exists(negated: bool, query: Query) -> Condition {
    Condition::Exists {
        negated,
        query: Box::new(query),
    }
}

fn one(dialect: Dialect, id: u32, alias: &str, table: Table, fields: Vec<Field>) -> Query {
    let _ = dialect;
    Query {
        fields,
        ..Query::of_table(SourceId(id), alias, table)
    }
}

/// `order_items` with its products, orders and customers.
fn shop(dialect: Dialect) -> Query {
    Query {
        sources: vec![
            source(OI, "oi", order_items(dialect)),
            source(P, "p", products(dialect)),
            source(O, "o", orders(dialect)),
            source(C, "c", customers(dialect)),
        ],
        joins: vec![
            join(
                P,
                JoinKind::Inner,
                vec![eq(P, "id", column(OI, "product_id"))],
            ),
            join(
                O,
                JoinKind::Inner,
                vec![eq(O, "id", column(OI, "order_id"))],
            ),
            join(
                C,
                JoinKind::Left,
                vec![
                    eq(C, "id", column(O, "customer_id")),
                    eq(C, "status", value("active")),
                ],
            ),
        ],
        ..Query::default()
    }
}

fn paid(dialect: Dialect) -> Query {
    Query {
        filter: Group::all(vec![
            eq(PA, "order_id", column(O, "id")),
            eq(PA, "status", value("paid")),
        ]),
        ..Query::of_table(SourceId(PA), "pa", payments(dialect))
    }
}

/// A canvas: units by country and category.
fn units_by_country(dialect: Dialect, custom: bool) -> Query {
    let mut filter = vec![
        Condition::Group(Group::any(vec![
            test(
                C,
                "country",
                Test::In {
                    values: vec!["VN".into(), "TH".into(), "SG".into()],
                    negated: false,
                },
            ),
            eq(P, "category", value("Tea")),
        ])),
        exists(false, paid(dialect)),
    ];
    if custom {
        filter.push(Condition::Custom(
            "extract(dow from o.created_at) in (0, 6)".into(),
        ));
    }
    Query {
        fields: vec![
            sorted(show(C, "country"), 1, false),
            show(P, "category"),
            sorted(
                filtered(
                    named(grouped(show(OI, "quantity"), Grouping::Sum), "units"),
                    compare(Op::Gt, value("100")),
                ),
                0,
                true,
            ),
            filtered(
                hidden(O, "created_at"),
                compare(Op::Ge, value("2026-01-01")),
            ),
        ],
        filter: Group::all(filter),
        ..shop(dialect)
    }
}

#[track_caller]
fn sql_of(query: &Query, dialect: Dialect) -> String {
    match sql(query, &target(dialect)) {
        Ok(text) => text,
        Err(problems) => panic!("{dialect:?}: {problems:#?}"),
    }
}

#[track_caller]
fn same_everywhere(query: impl Fn(Dialect) -> Query, expected: &str) {
    for dialect in ALL {
        assert_eq!(sql_of(&query(dialect), dialect), expected, "{dialect:?}");
    }
}

#[track_caller]
fn each(query: impl Fn(Dialect) -> Query, expected: &[(Dialect, &str)]) {
    for (dialect, text) in expected {
        assert_eq!(sql_of(&query(*dialect), *dialect), *text, "{dialect:?}");
    }
}

/// Text by database.
type Expected<'a> = &'a [(Dialect, &'a str)];

fn place(spot: Spot) -> Place {
    Place {
        path: Vec::new(),
        spot,
    }
}

fn problem(spot: Spot, kind: ProblemKind) -> Problem {
    Problem {
        at: place(spot),
        kind,
    }
}

#[track_caller]
fn problems_of(query: &Query, dialect: Dialect) -> Vec<Problem> {
    let found = problems(query, &target(dialect));
    assert_eq!(
        sql(query, &target(dialect)),
        Err(found.clone()),
        "sql gives the same problems"
    );
    found
}

fn filter_at(path: &[usize]) -> Spot {
    Spot::Condition(ConditionAt {
        owner: Owner::Filter,
        path: path.to_vec(),
    })
}

// ---- Units by country ----

#[test]
fn the_units_by_country_on_postgresql() {
    assert_eq!(
        sql_of(
            &units_by_country(Dialect::Postgres, true),
            Dialect::Postgres
        ),
        "select c.country, p.category, sum(oi.quantity) as units
from order_items oi
join products p on p.id = oi.product_id
join orders o on o.id = oi.order_id
left join customers c on c.id = o.customer_id and c.status = 'active'
where o.created_at >= '2026-01-01'
  and (c.country in ('VN', 'TH', 'SG') or p.category = 'Tea')
  and exists (select 1 from payments pa where pa.order_id = o.id and pa.status = 'paid')
  and extract(dow from o.created_at) in (0, 6)
group by c.country, p.category
having sum(oi.quantity) > 100
order by units desc, c.country;"
    );
}

#[test]
fn the_units_by_country_on_each_database() {
    let mysql = "select c.country, p.category, sum(oi.quantity) as units
from order_items oi
join products p on p.id = oi.product_id
join orders o on o.id = oi.order_id
left join customers c on c.id = o.customer_id and c.status = 'active'
where o.created_at >= '2026-01-01'
  and (c.country in ('VN', 'TH', 'SG') or p.category = 'Tea')
  and exists (select 1 from payments pa where pa.order_id = o.id and pa.status = 'paid')
group by c.country, p.category
having sum(oi.quantity) > 100
order by units desc, c.country;";
    each(
        |dialect| units_by_country(dialect, false),
        &[
            (Dialect::MySql, mysql),
            (Dialect::MariaDb, mysql),
            (
                Dialect::Sqlite,
                &mysql.replace("'2026-01-01'", "'2026-01-01 00:00:00'"),
            ),
            (
                Dialect::SqlServer,
                "select c.country, p.category, sum(cast(oi.quantity as bigint)) as units
from order_items oi
join products p on p.id = oi.product_id
join orders o on o.id = oi.order_id
left join customers c on c.id = o.customer_id and c.status = N'active'
where o.created_at >= '2026-01-01'
  and (c.country in (N'VN', N'TH', N'SG') or p.category = N'Tea')
  and exists (select 1 from payments pa where pa.order_id = o.id and pa.status = N'paid')
group by c.country, p.category
having sum(cast(oi.quantity as bigint)) > 100
order by units desc, c.country;",
            ),
        ],
    );
}

#[test]
fn generated_statements_are_reads() {
    let list = |dialect| Query {
        fields: vec![grouped(show(O, "status"), Grouping::List)],
        ..Query::of_table(SourceId(O), "o", orders(dialect))
    };
    for dialect in ALL {
        for query in [units_by_country(dialect, false), list(dialect)] {
            let text = sql_of(&query, dialect);
            let class = classify(&text, dialect.kind());
            assert_eq!(class.read, ReadCheck::Reads, "{dialect:?}: {text}");
            assert_eq!(class.verb, "SELECT", "{dialect:?}: {text}");
            assert_eq!(class.danger, None);
        }
    }
    assert!(sql_of(&list(Dialect::MySql), Dialect::MySql).contains("/*+ SET_VAR("));
    assert!(sql_of(&list(Dialect::MariaDb), Dialect::MariaDb).starts_with("set statement "));
}

// ---- Tables and names ----

#[test]
fn one_table_reads_the_same_everywhere() {
    same_everywhere(
        |dialect| {
            one(
                dialect,
                C,
                "c",
                customers(dialect),
                vec![show(C, "id"), show(C, "name")],
            )
        },
        "select c.id, c.name\nfrom customers c;",
    );
}

#[test]
fn a_table_outside_the_default_namespace_is_qualified() {
    let query = |dialect, namespace: &str| {
        let mut table = orders(dialect);
        table.namespace = namespace.to_owned();
        one(dialect, O, "o", table, vec![show(O, "id")])
    };
    assert_eq!(
        sql_of(&query(Dialect::Postgres, "sales"), Dialect::Postgres),
        "select o.id\nfrom sales.orders o;"
    );
    assert_eq!(
        sql_of(&query(Dialect::SqlServer, "Sales Data"), Dialect::SqlServer),
        "select o.id\nfrom [Sales Data].orders o;"
    );
    assert_eq!(
        sql_of(&query(Dialect::MySql, "archive"), Dialect::MySql),
        "select o.id\nfrom archive.orders o;"
    );
    assert_eq!(
        sql_of(&query(Dialect::Sqlite, ""), Dialect::Sqlite),
        "select o.id\nfrom orders o;"
    );
}

#[test]
fn names_are_quoted_where_the_database_needs_it() {
    let query = |dialect| {
        one(
            dialect,
            1,
            "od",
            table(
                dialect,
                "order details",
                &[
                    ("order", T::Int),
                    ("Unit Price", T::Dec),
                    ("Poznámka", T::Text),
                ],
                &[],
            ),
            vec![
                show(1, "order"),
                show(1, "Unit Price"),
                named(show(1, "order"), "Order No"),
            ],
        )
    };
    each(
        query,
        &[
            (
                Dialect::Postgres,
                "select od.\"order\", od.\"Unit Price\", od.\"order\" as \"Order No\"\nfrom \"order details\" od;",
            ),
            (
                Dialect::MySql,
                "select od.`order`, od.`Unit Price`, od.`order` as `Order No`\nfrom `order details` od;",
            ),
            (
                Dialect::MariaDb,
                "select od.`order`, od.`Unit Price`, od.`order` as `Order No`\nfrom `order details` od;",
            ),
            (
                Dialect::Sqlite,
                "select od.\"order\", od.\"Unit Price\", od.\"order\" as \"Order No\"\nfrom \"order details\" od;",
            ),
            (
                Dialect::SqlServer,
                "select od.[order], od.[Unit Price], od.[order] as [Order No]\nfrom [order details] od;",
            ),
        ],
    );
}

#[test]
fn a_renamed_column_gets_as_and_a_plain_one_does_not() {
    same_everywhere(
        |dialect| {
            one(
                dialect,
                C,
                "c",
                customers(dialect),
                vec![
                    show(C, "name"),
                    named(show(C, "country"), "land"),
                    named(show(C, "id"), " id "),
                ],
            )
        },
        "select c.name, c.country as land, c.id\nfrom customers c;",
    );
}

#[test]
fn a_long_select_list_puts_one_row_per_line() {
    let query = |dialect| {
        one(
            dialect,
            C,
            "c",
            customers(dialect),
            vec![
                show(C, "id"),
                named(show(C, "name"), "customer_name"),
                named(show(C, "country"), "customer_country"),
                named(show(C, "status"), "customer_status_today"),
            ],
        )
    };
    same_everywhere(
        query,
        "select
  c.id,
  c.name as customer_name,
  c.country as customer_country,
  c.status as customer_status_today
from customers c;",
    );
}

// ---- Joins ----

fn two(dialect: Dialect, kind: JoinKind) -> Query {
    Query {
        sources: vec![
            source(OI, "oi", order_items(dialect)),
            source(P, "p", products(dialect)),
        ],
        joins: vec![join(P, kind, vec![eq(P, "id", column(OI, "product_id"))])],
        fields: vec![show(OI, "id"), show(P, "name")],
        ..Query::default()
    }
}

#[test]
fn the_four_kinds_of_join() {
    for (kind, word) in [
        (JoinKind::Inner, "join"),
        (JoinKind::Left, "left join"),
        (JoinKind::Right, "right join"),
        (JoinKind::Full, "full join"),
    ] {
        let expected = format!(
            "select oi.id, p.name\nfrom order_items oi\n{word} products p on p.id = oi.product_id;"
        );
        for dialect in [Dialect::Postgres, Dialect::Sqlite, Dialect::SqlServer] {
            assert_eq!(
                sql_of(&two(dialect, kind), dialect),
                expected,
                "{dialect:?}"
            );
        }
        for dialect in [Dialect::MySql, Dialect::MariaDb] {
            let found = problems(&two(dialect, kind), &target(dialect));
            if kind == JoinKind::Full {
                assert_eq!(
                    found,
                    vec![problem(Spot::Join(SourceId(P)), ProblemKind::FullJoin)]
                );
            } else {
                assert_eq!(sql_of(&two(dialect, kind), dialect), expected);
            }
        }
    }
}

#[test]
fn a_join_is_written_after_the_boxes_its_condition_names() {
    let query = |dialect| Query {
        sources: vec![
            source(OI, "oi", order_items(dialect)),
            source(C, "c", customers(dialect)),
            source(O, "o", orders(dialect)),
        ],
        joins: vec![
            join(
                C,
                JoinKind::Left,
                vec![eq(C, "id", column(O, "customer_id"))],
            ),
            join(
                O,
                JoinKind::Inner,
                vec![eq(O, "id", column(OI, "order_id"))],
            ),
        ],
        fields: vec![show(OI, "id"), show(C, "name")],
        ..Query::default()
    };
    same_everywhere(
        query,
        "select oi.id, c.name
from order_items oi
join orders o on o.id = oi.order_id
left join customers c on c.id = o.customer_id;",
    );
}

#[test]
fn join_conditions_take_every_operator_and_groups() {
    let query = |dialect| Query {
        joins: vec![Join {
            source: SourceId(P),
            kind: JoinKind::Inner,
            on: Group::all(vec![
                eq(P, "id", column(OI, "product_id")),
                Condition::Group(Group::any(vec![
                    test(P, "price", compare(Op::Le, column(OI, "price"))),
                    test(
                        P,
                        "price",
                        Test::Between {
                            low: value("1"),
                            high: value("2.5"),
                        },
                    ),
                ])),
            ]),
        }],
        ..two(dialect, JoinKind::Inner)
    };
    same_everywhere(
        query,
        "select oi.id, p.name
from order_items oi
join products p on p.id = oi.product_id and (p.price <= oi.price or p.price between 1 and 2.5);",
    );
}

// ---- Conditions and values ----

fn where_of(dialect: Dialect, condition: Condition) -> String {
    let query = Query {
        filter: Group::all(vec![condition]),
        ..one(dialect, O, "o", orders(dialect), vec![show(O, "id")])
    };
    let text = sql_of(&query, dialect);
    text.lines()
        .find_map(|line| line.strip_prefix("where "))
        .map(|line| line.trim_end_matches(';').to_owned())
        .unwrap_or_default()
}

#[test]
fn each_operator() {
    let cases: Vec<(Condition, &str)> = vec![
        (eq(O, "id", value("5")), "o.id = 5"),
        (test(O, "id", compare(Op::Ne, value("5"))), "o.id <> 5"),
        (test(O, "id", compare(Op::Lt, value("5"))), "o.id < 5"),
        (test(O, "id", compare(Op::Le, value("5"))), "o.id <= 5"),
        (test(O, "id", compare(Op::Gt, value(" -5 "))), "o.id > -5"),
        (
            test(O, "total", compare(Op::Ge, value("1.5e3"))),
            "o.total >= 1.5e3",
        ),
        (
            test(O, "status", compare(Op::Like, value("pa%"))),
            "o.status like 'pa%'",
        ),
        (
            test(O, "id", compare(Op::Like, value("1%"))),
            "o.id like '1%'",
        ),
        (
            test(
                O,
                "id",
                Test::Between {
                    low: value("1"),
                    high: value("9"),
                },
            ),
            "o.id between 1 and 9",
        ),
        (
            test(
                O,
                "id",
                Test::In {
                    values: vec!["1".into(), "2".into()],
                    negated: false,
                },
            ),
            "o.id in (1, 2)",
        ),
        (
            test(
                O,
                "id",
                Test::In {
                    values: vec!["1".into()],
                    negated: true,
                },
            ),
            "o.id not in (1)",
        ),
        (
            test(O, "status", Test::Null { negated: false }),
            "o.status is null",
        ),
        (
            test(O, "status", Test::Null { negated: true }),
            "o.status is not null",
        ),
        (
            eq(O, "customer_id", column(O, "id")),
            "o.customer_id = o.id",
        ),
    ];
    for (condition, expected) in cases {
        for dialect in [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite] {
            assert_eq!(
                where_of(dialect, condition.clone()),
                expected,
                "{dialect:?}"
            );
        }
    }
    assert_eq!(
        where_of(
            Dialect::SqlServer,
            test(O, "status", compare(Op::Like, value("pa%")))
        ),
        "o.status like N'pa%'"
    );
}

#[test]
fn equal_with_null_on_each_database_and_version() {
    let condition = test(O, "status", compare(Op::NotDistinct, column(O, "total")));
    let at = |dialect, version| {
        let query = Query {
            filter: Group::all(vec![condition.clone()]),
            ..one(dialect, O, "o", orders(dialect), vec![show(O, "id")])
        };
        let target = Target {
            version,
            ..target(dialect)
        };
        let text = sql(&query, &target).unwrap();
        text.lines().nth(2).unwrap().to_owned()
    };
    let standard = "where o.status is not distinct from o.total;";
    let long = "where (o.status = o.total or (o.status is null and o.total is null));";
    assert_eq!(at(Dialect::Postgres, Some((13, 0))), standard);
    assert_eq!(at(Dialect::Sqlite, None), standard);
    assert_eq!(at(Dialect::SqlServer, Some((16, 0))), standard);
    assert_eq!(at(Dialect::SqlServer, Some((17, 0))), standard);
    assert_eq!(at(Dialect::SqlServer, Some((15, 0))), long);
    assert_eq!(at(Dialect::SqlServer, None), long);
    assert_eq!(
        at(Dialect::MySql, Some((8, 0))),
        "where o.status <=> o.total;"
    );
    assert_eq!(
        at(Dialect::MariaDb, Some((10, 11))),
        "where o.status <=> o.total;"
    );
}

#[test]
fn values_are_written_by_the_column_kind() {
    use Dialect::*;
    let cases: Vec<(&str, &str, Expected)> = vec![
        ("id", " 42 ", &[(Postgres, "42"), (SqlServer, "42")]),
        ("total", "-0.5", &[(MySql, "-0.5"), (Sqlite, "-0.5")]),
        (
            "status",
            "it's",
            &[
                (Postgres, "'it''s'"),
                (MySql, "'it''s'"),
                (Sqlite, "'it''s'"),
                (SqlServer, "N'it''s'"),
            ],
        ),
        (
            "status",
            "a\\b",
            &[
                (Postgres, "E'a\\\\b'"),
                (MySql, "_utf8mb4 X'615C62'"),
                (MariaDb, "_utf8mb4 X'615C62'"),
                (Sqlite, "'a\\b'"),
                (SqlServer, "N'a\\b'"),
            ],
        ),
        (
            "status",
            "Doručené",
            &[(Postgres, "'Doručené'"), (SqlServer, "N'Doručené'")],
        ),
        ("status", " spaced ", &[(Postgres, "' spaced '")]),
        (
            "due",
            "2026-01-02",
            &[(Postgres, "'2026-01-02'"), (SqlServer, "'2026-01-02'")],
        ),
        (
            "created_at",
            "2026-01-02 10:30",
            &[
                (Postgres, "'2026-01-02 10:30'"),
                (SqlServer, "'2026-01-02 10:30'"),
            ],
        ),
        (
            "created_at",
            "2026-01-02T10:30:05.123456",
            &[(MySql, "'2026-01-02 10:30:05.123456'")],
        ),
        (
            "paid_at",
            "2026-01-02 10:30:00+07:00",
            &[
                (Postgres, "'2026-01-02 10:30:00+07:00'"),
                (SqlServer, "'2026-01-02 10:30:00+07:00'"),
            ],
        ),
        (
            "paid_at",
            "2026-01-02 10:30Z",
            &[
                (
                    MySql,
                    "convert_tz('2026-01-02 10:30', '+00:00', @@session.time_zone)",
                ),
                (Postgres, "'2026-01-02 10:30+00:00'"),
            ],
        ),
        (
            "paid_at",
            "2026-01-02 10:30:00.5-0530",
            &[(
                MariaDb,
                "convert_tz('2026-01-02 10:30:00.5', '-05:30', @@session.time_zone)",
            )],
        ),
        (
            "paid_at",
            "2026-01-02T10:30+07",
            &[
                (
                    MariaDb,
                    "convert_tz('2026-01-02 10:30', '+07:00', @@session.time_zone)",
                ),
                (SqlServer, "'2026-01-02 10:30+07:00'"),
                (Postgres, "'2026-01-02 10:30+07:00'"),
            ],
        ),
        (
            "paid_at",
            "2026-01-02 10:30",
            &[(MySql, "'2026-01-02 10:30'")],
        ),
        (
            "logged_at",
            "2026-01-02",
            &[(SqlServer, "'20260102'"), (Postgres, "'2026-01-02'")],
        ),
        (
            "logged_at",
            "2026-01-02 10:30",
            &[(SqlServer, "'2026-01-02T10:30:00'")],
        ),
        (
            "logged_at",
            "2026-01-02 10:30:15.5",
            &[(SqlServer, "'2026-01-02T10:30:15.5'")],
        ),
        (
            "created_at",
            "2026-01-02",
            &[
                (Sqlite, "'2026-01-02 00:00:00'"),
                (Postgres, "'2026-01-02'"),
            ],
        ),
        (
            "created_at",
            "2026-01-02T10:30",
            &[(Sqlite, "'2026-01-02 10:30:00'")],
        ),
        (
            "created_at",
            "2026-01-02 10:30:05.000",
            &[
                (Sqlite, "'2026-01-02 10:30:05'"),
                (MySql, "'2026-01-02 10:30:05.000'"),
            ],
        ),
        (
            "created_at",
            "2026-01-02 10:30:05.120",
            &[(Sqlite, "'2026-01-02 10:30:05.120'")],
        ),
        ("due", "2026-01-02", &[(Sqlite, "'2026-01-02'")]),
    ];
    for (name, typed, expected) in cases {
        for (dialect, literal) in expected {
            assert_eq!(
                where_of(*dialect, eq(O, name, value(typed))),
                format!("o.{name} = {literal}"),
                "{dialect:?} {typed}"
            );
        }
    }
}

#[test]
fn booleans_are_written_by_the_database() {
    for (dialect, yes, no) in [
        (Dialect::Postgres, "true", "false"),
        (Dialect::MySql, "1", "0"),
        (Dialect::MariaDb, "1", "0"),
        (Dialect::Sqlite, "1", "0"),
        (Dialect::SqlServer, "1", "0"),
    ] {
        let query = |typed: &str| Query {
            filter: Group::all(vec![eq(C, "vip", value(typed))]),
            ..one(dialect, C, "c", customers(dialect), vec![show(C, "id")])
        };
        for typed in ["true", "TRUE", "True", "1"] {
            assert!(sql_of(&query(typed), dialect).ends_with(&format!("where c.vip = {yes};")));
        }
        for typed in ["false", "False", "0"] {
            assert!(sql_of(&query(typed), dialect).ends_with(&format!("where c.vip = {no};")));
        }
    }
}

#[test]
fn values_of_a_computed_column_are_numbers_when_they_look_like_one() {
    let query = |dialect, typed: &str| Query {
        fields: vec![
            show(O, "id"),
            filtered(
                computed("o.total * 2", "doubled"),
                compare(Op::Gt, value(typed)),
            ),
        ],
        ..Query::of_table(SourceId(O), "o", orders(dialect))
    };
    assert_eq!(
        sql_of(&query(Dialect::Sqlite, "100"), Dialect::Sqlite),
        "select o.id, o.total * 2 as doubled\nfrom orders o\nwhere (o.total * 2) > 100;"
    );
    assert_eq!(
        sql_of(&query(Dialect::SqlServer, "abc"), Dialect::SqlServer),
        "select o.id, o.total * 2 as doubled\nfrom orders o\nwhere (o.total * 2) > N'abc';"
    );
}

#[test]
fn filter_box_groups_get_brackets_only_where_needed() {
    let any = Condition::Group(Group::any(vec![
        eq(O, "status", value("new")),
        eq(O, "status", value("paid")),
    ]));
    let all = Condition::Group(Group::all(vec![
        eq(O, "id", value("1")),
        eq(O, "total", value("2")),
    ]));
    let query = |filter: Group| Query {
        filter,
        ..one(
            Dialect::Postgres,
            O,
            "o",
            orders(Dialect::Postgres),
            vec![show(O, "id")],
        )
    };
    let text = |filter| sql_of(&query(filter), Dialect::Postgres);
    assert_eq!(
        text(Group::all(vec![any.clone()])),
        "select o.id\nfrom orders o\nwhere o.status = 'new' or o.status = 'paid';"
    );
    assert_eq!(
        text(Group::all(vec![any.clone(), all.clone()])),
        "select o.id
from orders o
where (o.status = 'new' or o.status = 'paid')
  and o.id = 1
  and o.total = 2;"
    );
    assert_eq!(
        text(Group::any(vec![all.clone(), any.clone()])),
        "select o.id
from orders o
where (o.id = 1 and o.total = 2) or o.status = 'new' or o.status = 'paid';"
    );
    assert_eq!(
        text(Group::any(vec![eq(O, "id", value("1"))])),
        "select o.id\nfrom orders o\nwhere o.id = 1;"
    );
    assert_eq!(
        text(Group::all(vec![Condition::Group(Group::any(vec![]))])),
        "select o.id\nfrom orders o;"
    );
    let with_row = Query {
        fields: vec![
            show(O, "id"),
            filtered(hidden(O, "total"), compare(Op::Gt, value("5"))),
        ],
        ..query(Group::any(vec![
            eq(O, "id", value("1")),
            eq(O, "id", value("2")),
        ]))
    };
    assert_eq!(
        sql_of(&with_row, Dialect::Postgres),
        "select o.id
from orders o
where o.total > 5
  and (o.id = 1 or o.id = 2);"
    );
}

#[test]
fn custom_conditions_keep_their_meaning_next_to_others() {
    let query = |items: Vec<Condition>| Query {
        filter: Group::all(items),
        ..one(
            Dialect::MySql,
            O,
            "o",
            orders(Dialect::MySql),
            vec![show(O, "id")],
        )
    };
    let text = |items| sql_of(&query(items), Dialect::MySql);
    let or = Condition::Custom("o.id = 1 or o.id = 2".into());
    let pipes = Condition::Custom("o.id = 1 || o.id = 2".into());
    let bracketed = Condition::Custom("(o.id = 1 or o.id = 2) and o.total > 0".into());
    let plain = eq(O, "status", value("new"));
    assert_eq!(
        text(vec![or.clone()]),
        "select o.id\nfrom orders o\nwhere o.id = 1 or o.id = 2;"
    );
    assert_eq!(
        text(vec![plain.clone(), or.clone()]),
        "select o.id\nfrom orders o\nwhere o.status = 'new'\n  and (o.id = 1 or o.id = 2);"
    );
    assert_eq!(
        text(vec![plain.clone(), pipes]),
        "select o.id\nfrom orders o\nwhere o.status = 'new'\n  and (o.id = 1 || o.id = 2);"
    );
    assert_eq!(
        text(vec![plain.clone(), bracketed]),
        "select o.id\nfrom orders o\nwhere o.status = 'new'\n  and (o.id = 1 or o.id = 2) and o.total > 0;"
    );
    assert_eq!(
        text(vec![
            Condition::Group(Group::any(vec![plain.clone(), or.clone()])),
            plain.clone()
        ]),
        "select o.id\nfrom orders o\nwhere (o.status = 'new' or o.id = 1 or o.id = 2)\n  and o.status = 'new';"
    );
    assert_eq!(
        text(vec![
            plain.clone(),
            Condition::Custom("o.status = 'or' -- or\nand o.id > 0".into()),
        ]),
        "select o.id\nfrom orders o\nwhere o.status = 'new'\n  and o.status = 'or' /* or */ and o.id > 0;"
    );
}

#[test]
fn a_line_comment_in_typed_sql_ends_before_what_follows() {
    let query = Query {
        fields: vec![
            computed("o.total -- before tax\n * 2", "doubled"),
            show(O, "id"),
        ],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::Postgres))
    };
    assert_eq!(
        sql_of(&query, Dialect::Postgres),
        "select o.total /* before tax */ * 2 as doubled, o.id\nfrom orders o;"
    );
    let note = Query {
        fields: vec![computed("o.status || '\n'", "note"), show(O, "id")],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::Postgres))
    };
    assert_eq!(
        sql_of(&note, Dialect::Postgres),
        "select o.status || '\n' as note, o.id\nfrom orders o;"
    );
}

// ---- Grouping ----

fn total(dialect: Dialect, field: Field) -> String {
    sql_of(
        &Query {
            fields: vec![field],
            ..Query::of_table(SourceId(O), "o", orders(dialect))
        },
        dialect,
    )
}

#[test]
fn day_month_and_year_are_the_first_day_as_a_date() {
    use Dialect::*;
    let cases: [(Grouping, &str, Expected); 3] = [
        (
            Grouping::Day,
            "created_at_day",
            &[
                (Postgres, "cast(o.created_at as date)"),
                (MySql, "cast(o.created_at as date)"),
                (Sqlite, "date(o.created_at)"),
                (SqlServer, "cast(o.created_at as date)"),
            ],
        ),
        (
            Grouping::Month,
            "created_at_month",
            &[
                (Postgres, "date_trunc('month', o.created_at)::date"),
                (
                    MariaDb,
                    "cast(date_format(o.created_at, '%Y-%m-01') as date)",
                ),
                (Sqlite, "strftime('%Y-%m-01', o.created_at)"),
                (
                    SqlServer,
                    "datefromparts(year(o.created_at), month(o.created_at), 1)",
                ),
            ],
        ),
        (
            Grouping::Year,
            "created_at_year",
            &[
                (Postgres, "date_trunc('year', o.created_at)::date"),
                (MySql, "cast(date_format(o.created_at, '%Y-01-01') as date)"),
                (Sqlite, "strftime('%Y-01-01', o.created_at)"),
                (SqlServer, "datefromparts(year(o.created_at), 1, 1)"),
            ],
        ),
    ];
    for (group, name, expected) in cases {
        for &(dialect, expression) in expected {
            assert_eq!(
                total(dialect, grouped(show(O, "created_at"), group.clone())),
                format!("select {expression} as {name}\nfrom orders o\ngroup by {expression};"),
                "{dialect:?}"
            );
        }
    }
}

#[test]
fn a_filter_on_a_month_row_tests_the_month() {
    let field = filtered(
        grouped(show(O, "paid_at"), Grouping::Month),
        compare(Op::Ge, value("2026-03-01")),
    );
    assert_eq!(
        total(Dialect::Postgres, field.clone()),
        "select date_trunc('month', o.paid_at)::date as paid_at_month
from orders o
where date_trunc('month', o.paid_at)::date >= '2026-03-01'
group by date_trunc('month', o.paid_at)::date;"
    );
    assert_eq!(
        total(Dialect::SqlServer, field),
        "select datefromparts(year(o.paid_at), month(o.paid_at), 1) as paid_at_month
from orders o
where datefromparts(year(o.paid_at), month(o.paid_at), 1) >= '2026-03-01'
group by datefromparts(year(o.paid_at), month(o.paid_at), 1);"
    );
}

#[test]
fn each_total() {
    use Dialect::*;
    let count_if = Grouping::CountIf(compare(Op::Eq, value("paid")));
    let cases: Vec<(Field, &[(Dialect, &str)])> = vec![
        (
            grouped(show(O, "id"), Grouping::Count),
            &[
                (Postgres, "count(o.id) as count_id"),
                (SqlServer, "count(o.id) as count_id"),
            ],
        ),
        (
            grouped(show(O, "customer_id"), Grouping::CountDistinct),
            &[(
                MySql,
                "count(distinct o.customer_id) as count_distinct_customer_id",
            )],
        ),
        (
            grouped(show(O, "status"), count_if),
            &[
                (
                    Postgres,
                    "sum(case when o.status = 'paid' then 1 else 0 end) as count_if_status",
                ),
                (
                    SqlServer,
                    "sum(case when o.status = N'paid' then 1 else 0 end) as count_if_status",
                ),
            ],
        ),
        (
            grouped(show(O, "total"), Grouping::Sum),
            &[
                (Postgres, "sum(o.total) as sum_total"),
                (SqlServer, "sum(o.total) as sum_total"),
            ],
        ),
        (
            grouped(show(O, "id"), Grouping::Sum),
            &[
                (MySql, "sum(o.id) as sum_id"),
                (SqlServer, "sum(cast(o.id as bigint)) as sum_id"),
            ],
        ),
        (
            grouped(show(O, "lines"), Grouping::Sum),
            &[(SqlServer, "sum(o.lines) as sum_lines")],
        ),
        (
            grouped(show(O, "total"), Grouping::Avg),
            &[
                (SqlServer, "avg(o.total) as avg_total"),
                (Sqlite, "avg(o.total) as avg_total"),
            ],
        ),
        (
            grouped(show(O, "customer_id"), Grouping::Avg),
            &[
                (Postgres, "avg(o.customer_id) as avg_customer_id"),
                (
                    SqlServer,
                    "avg(cast(o.customer_id as decimal(38, 6))) as avg_customer_id",
                ),
            ],
        ),
        (
            grouped(show(O, "lines"), Grouping::Avg),
            &[(
                SqlServer,
                "avg(cast(o.lines as decimal(38, 6))) as avg_lines",
            )],
        ),
        (
            grouped(show(O, "created_at"), Grouping::Min),
            &[(MariaDb, "min(o.created_at) as min_created_at")],
        ),
        (
            grouped(show(O, "status"), Grouping::Max),
            &[(SqlServer, "max(o.status) as max_status")],
        ),
    ];
    for (field, expected) in cases {
        for (dialect, item) in expected {
            assert_eq!(
                total(*dialect, field.clone()),
                format!("select {item}\nfrom orders o;"),
                "{dialect:?}"
            );
        }
    }
}

#[test]
fn list_is_whole_on_each_database() {
    let field = grouped(show(O, "status"), Grouping::List);
    each(
        |dialect| Query {
            fields: vec![field.clone()],
            ..Query::of_table(SourceId(O), "o", orders(dialect))
        },
        &[
            (
                Dialect::Postgres,
                "select string_agg(o.status::text, ', ' order by o.status) as list_status\nfrom orders o;",
            ),
            (
                Dialect::MySql,
                "select /*+ SET_VAR(group_concat_max_len = 1073741824) */
  group_concat(o.status order by o.status separator ', ') as list_status
from orders o;",
            ),
            (
                Dialect::MariaDb,
                "set statement group_concat_max_len = 1073741824 for
select group_concat(o.status order by o.status separator ', ') as list_status
from orders o;",
            ),
            (
                Dialect::Sqlite,
                "select group_concat(o.status, ', ' order by o.status) as list_status\nfrom orders o;",
            ),
            (
                Dialect::SqlServer,
                "select
  string_agg(cast(o.status as nvarchar(max)), ', ') within group (order by o.status) as list_status
from orders o;",
            ),
        ],
    );
}

#[test]
fn a_list_in_a_subquery_still_lifts_the_limit_for_the_whole_statement() {
    let inner = |dialect| Query {
        fields: vec![
            show(O, "customer_id"),
            named(grouped(show(O, "status"), Grouping::List), "statuses"),
        ],
        ..Query::of_table(SourceId(O), "o", orders(dialect))
    };
    let query = |dialect| Query {
        sources: vec![subquery(9, "s", inner(dialect))],
        fields: vec![show(9, "statuses")],
        ..Query::default()
    };
    let mysql = sql_of(&query(Dialect::MySql), Dialect::MySql);
    assert!(
        mysql.starts_with("select /*+ SET_VAR(group_concat_max_len = 1073741824) */ s.statuses\n"),
        "{mysql}"
    );
    assert_eq!(mysql.matches("SET_VAR").count(), 1);
    let mariadb = sql_of(&query(Dialect::MariaDb), Dialect::MariaDb);
    assert!(
        mariadb.starts_with(
            "set statement group_concat_max_len = 1073741824 for\nselect s.statuses\n"
        )
    );
}

#[test]
fn rows_without_a_grouping_group_when_another_totals() {
    let query = |dialect| Query {
        fields: vec![
            show(O, "status"),
            grouped(show(O, "customer_id"), Grouping::GroupBy),
            grouped(show(O, "total"), Grouping::Sum),
            hidden(O, "id"),
        ],
        ..Query::of_table(SourceId(O), "o", orders(dialect))
    };
    same_everywhere(
        |dialect| {
            let mut query = query(dialect);
            query.fields[2].group = Grouping::Max;
            query
        },
        "select o.status, o.customer_id, max(o.total) as max_total
from orders o
group by o.status, o.customer_id;",
    );
    let canvas = query(Dialect::Postgres);
    assert!(is_auto(&canvas, 0));
    assert!(!is_auto(&canvas, 1));
    assert!(!is_auto(&canvas, 2));
    assert!(!is_auto(&canvas, 3));
    assert!(!is_auto(&canvas, 9));
    let mut plain = canvas.clone();
    plain.fields[2].group = Grouping::None;
    plain.fields[1].group = Grouping::None;
    assert!(!is_auto(&plain, 0));
    assert_eq!(
        sql_of(&plain, Dialect::Postgres),
        "select o.status, o.customer_id, o.total\nfrom orders o;"
    );
}

#[test]
fn a_group_by_row_may_be_hidden_and_keys_are_written_once() {
    let query = Query {
        fields: vec![
            grouped(hidden(O, "customer_id"), Grouping::GroupBy),
            grouped(show(O, "customer_id"), Grouping::GroupBy),
            named(grouped(show(O, "id"), Grouping::Count), "orders"),
        ],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::Postgres))
    };
    assert_eq!(
        sql_of(&query, Dialect::Postgres),
        "select o.customer_id, count(o.id) as orders\nfrom orders o\ngroup by o.customer_id;"
    );
}

#[test]
fn filters_of_totals_go_to_having_and_repeat_the_total() {
    let query = |dialect| Query {
        fields: vec![
            grouped(show(O, "customer_id"), Grouping::GroupBy),
            filtered(
                named(grouped(show(O, "id"), Grouping::Count), "orders"),
                compare(Op::Ge, value("3")),
            ),
            filtered(
                grouped(hidden(O, "total"), Grouping::Sum),
                compare(Op::Gt, value("1000")),
            ),
            filtered(show(O, "status"), compare(Op::Ne, value("void"))),
        ],
        ..Query::of_table(SourceId(O), "o", orders(dialect))
    };
    each(
        query,
        &[
            (
                Dialect::Postgres,
                "select o.customer_id, count(o.id) as orders, o.status
from orders o
where o.status <> 'void'
group by o.customer_id, o.status
having count(o.id) >= 3
  and sum(o.total) > 1000;",
            ),
            (
                Dialect::SqlServer,
                "select o.customer_id, count(o.id) as orders, o.status
from orders o
where o.status <> N'void'
group by o.customer_id, o.status
having count(o.id) >= 3
  and sum(o.total) > 1000;",
            ),
        ],
    );
}

#[test]
fn computed_columns_with_totals() {
    let revenue = "oi.quantity * oi.price";
    let query = |dialect, group: Grouping| Query {
        fields: vec![
            grouped(show(OI, "order_id"), Grouping::GroupBy),
            grouped(computed(revenue, "revenue"), group),
        ],
        ..Query::of_table(SourceId(OI), "oi", order_items(dialect))
    };
    assert_eq!(
        sql_of(&query(Dialect::Postgres, Grouping::Sum), Dialect::Postgres),
        "select oi.order_id, sum(oi.quantity * oi.price) as revenue
from order_items oi
group by oi.order_id;"
    );
    assert_eq!(
        sql_of(
            &query(Dialect::SqlServer, Grouping::Avg),
            Dialect::SqlServer
        ),
        "select oi.order_id, avg(cast(oi.quantity * oi.price as decimal(38, 6))) as revenue
from order_items oi
group by oi.order_id;"
    );
    assert_eq!(
        sql_of(&query(Dialect::Postgres, Grouping::List), Dialect::Postgres),
        "select
  oi.order_id,
  string_agg((oi.quantity * oi.price)::text, ', ' order by oi.quantity * oi.price) as revenue
from order_items oi
group by oi.order_id;"
    );
    assert_eq!(
        sql_of(
            &query(Dialect::Postgres, Grouping::GroupBy),
            Dialect::Postgres
        ),
        "select oi.order_id, oi.quantity * oi.price as revenue
from order_items oi
group by oi.order_id, oi.quantity * oi.price;"
    );
    let count_if = Query {
        fields: vec![named(
            grouped(
                computed(revenue, ""),
                Grouping::CountIf(compare(Op::Gt, value("100"))),
            ),
            "big",
        )],
        ..Query::of_table(SourceId(OI), "oi", order_items(Dialect::MySql))
    };
    assert_eq!(
        sql_of(&count_if, Dialect::MySql),
        "select sum(case when (oi.quantity * oi.price) > 100 then 1 else 0 end) as big
from order_items oi;"
    );
    let call = Query {
        fields: vec![
            show(OI, "id"),
            filtered(
                computed("abs(oi.price)", "size"),
                compare(Op::Lt, value("5")),
            ),
        ],
        ..Query::of_table(SourceId(OI), "oi", order_items(Dialect::Postgres))
    };
    assert_eq!(
        sql_of(&call, Dialect::Postgres),
        "select oi.id, abs(oi.price) as size\nfrom order_items oi\nwhere abs(oi.price) < 5;"
    );
}

#[test]
fn totals_over_the_totals_of_a_subquery_keep_their_fraction_on_sql_server() {
    let inner = Query {
        fields: vec![
            grouped(show(O, "customer_id"), Grouping::GroupBy),
            named(grouped(show(O, "id"), Grouping::Count), "orders"),
            named(grouped(show(O, "id"), Grouping::Sum), "ids"),
        ],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::SqlServer))
    };
    let query = Query {
        sources: vec![subquery(9, "s", inner)],
        fields: vec![
            named(grouped(show(9, "orders"), Grouping::Avg), "per_customer"),
            named(grouped(show(9, "orders"), Grouping::Sum), "all_orders"),
            named(grouped(show(9, "ids"), Grouping::Avg), "mean_ids"),
        ],
        ..Query::default()
    };
    assert_eq!(
        sql_of(&query, Dialect::SqlServer),
        "select
  avg(cast(s.orders as decimal(38, 6))) as per_customer,
  sum(cast(s.orders as bigint)) as all_orders,
  avg(cast(s.ids as decimal(38, 6))) as mean_ids
from (
  select o.customer_id, count(o.id) as orders, sum(cast(o.id as bigint)) as ids
  from orders o
  group by o.customer_id
) s;"
    );
}

// ---- Sort, Distinct, Limit, Offset ----

#[test]
fn sort_by_rank_with_columns_names_and_hidden_rows() {
    let query = |dialect| Query {
        fields: vec![
            sorted(show(O, "status"), 2, false),
            sorted(named(grouped(show(O, "id"), Grouping::Count), "n"), 0, true),
            grouped(show(O, "customer_id"), Grouping::GroupBy),
            sorted(grouped(hidden(O, "total"), Grouping::Max), 1, false),
            sorted(named(show(O, "created_at"), "Created"), 2, true),
        ],
        ..Query::of_table(SourceId(O), "o", orders(dialect))
    };
    each(
        query,
        &[
            (
                Dialect::Postgres,
                "select o.status, count(o.id) as n, o.customer_id, o.created_at as \"Created\"
from orders o
group by o.status, o.customer_id, o.created_at
order by n desc, max(o.total), o.status, o.created_at desc;",
            ),
            (
                Dialect::SqlServer,
                "select o.status, count(o.id) as n, o.customer_id, o.created_at as Created
from orders o
group by o.status, o.customer_id, o.created_at
order by n desc, max(o.total), o.status, o.created_at desc;",
            ),
        ],
    );
}

#[test]
fn distinct_limit_and_offset() {
    let query = |dialect, limit, offset| Query {
        distinct: true,
        limit,
        offset,
        fields: vec![sorted(show(C, "country"), 0, false)],
        ..Query::of_table(SourceId(C), "c", customers(dialect))
    };
    let both = |dialect| query(dialect, Some(10), Some(20));
    let limit = |dialect| query(dialect, Some(10), None);
    each(
        limit,
        &[
            (
                Dialect::Postgres,
                "select distinct c.country\nfrom customers c\norder by c.country\nlimit 10;",
            ),
            (
                Dialect::SqlServer,
                "select distinct top (10) c.country\nfrom customers c\norder by c.country;",
            ),
        ],
    );
    each(
        both,
        &[
            (
                Dialect::MariaDb,
                "select distinct c.country\nfrom customers c\norder by c.country\nlimit 10 offset 20;",
            ),
            (
                Dialect::SqlServer,
                "select distinct c.country
from customers c
order by c.country
offset 20 rows fetch next 10 rows only;",
            ),
        ],
    );
    let unsorted = Query {
        distinct: false,
        limit: Some(5),
        fields: vec![show(C, "name")],
        ..Query::of_table(SourceId(C), "c", customers(Dialect::SqlServer))
    };
    assert_eq!(
        sql_of(&unsorted, Dialect::SqlServer),
        "select top (5) c.name\nfrom customers c;"
    );
    assert_eq!(
        sql_of(
            &Query {
                limit: Some(0),
                ..unsorted.clone()
            },
            Dialect::SqlServer
        ),
        "select top (0) c.name\nfrom customers c;"
    );
}

// ---- Subqueries ----

fn by_country(dialect: Dialect, status: bool) -> Query {
    Query {
        fields: vec![
            grouped(show(C, "country"), Grouping::GroupBy),
            named(grouped(show(C, "id"), Grouping::Count), "n"),
        ],
        filter: if status {
            Group::all(vec![eq(C, "status", value("active"))])
        } else {
            Group::default()
        },
        ..Query::of_table(SourceId(C), "c", customers(dialect))
    }
}

#[test]
fn a_short_subquery_stays_on_its_line() {
    let query = |dialect| Query {
        sources: vec![subquery(9, "s", by_country(dialect, false))],
        fields: vec![
            show(9, "country"),
            filtered(show(9, "n"), compare(Op::Gt, value("10"))),
        ],
        ..Query::default()
    };
    same_everywhere(
        query,
        "select s.country, s.n
from (select c.country, count(c.id) as n from customers c group by c.country) s
where s.n > 10;",
    );
}

#[test]
fn a_long_subquery_goes_over_its_own_lines() {
    let query = |dialect| Query {
        sources: vec![
            source(O, "o", orders(dialect)),
            subquery(9, "s", by_country(dialect, true)),
        ],
        joins: vec![join(9, JoinKind::Left, vec![eq(9, "n", column(O, "id"))])],
        fields: vec![show(O, "id"), show(9, "country")],
        ..Query::default()
    };
    each(
        query,
        &[
            (
                Dialect::Postgres,
                "select o.id, s.country
from orders o
left join (
  select c.country, count(c.id) as n
  from customers c
  where c.status = 'active'
  group by c.country
) s on s.n = o.id;",
            ),
            (
                Dialect::SqlServer,
                "select o.id, s.country
from orders o
left join (
  select c.country, count(c.id) as n
  from customers c
  where c.status = N'active'
  group by c.country
) s on s.n = o.id;",
            ),
        ],
    );
}

#[test]
fn a_subquery_keeps_its_sort_only_with_a_limit() {
    let inner = |limit| Query {
        limit,
        fields: vec![sorted(show(O, "id"), 0, true), show(O, "total")],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::SqlServer))
    };
    let outer = |limit| Query {
        sources: vec![subquery(9, "t", inner(limit))],
        fields: vec![show(9, "id")],
        ..Query::default()
    };
    assert_eq!(
        sql_of(&outer(None), Dialect::SqlServer),
        "select t.id\nfrom (select o.id, o.total from orders o) t;"
    );
    assert_eq!(
        sql_of(&outer(Some(3)), Dialect::SqlServer),
        "select t.id\nfrom (select top (3) o.id, o.total from orders o order by o.id desc) t;"
    );
    let mut paged = outer(Some(3));
    if let SourceBody::Subquery(inner) = &mut paged.sources[0].body {
        inner.offset = Some(6);
    }
    assert_eq!(
        sql_of(&paged, Dialect::SqlServer),
        "select t.id
from (
  select o.id, o.total
  from orders o
  order by o.id desc
  offset 6 rows fetch next 3 rows only
) t;"
    );
}

#[test]
fn has_rows_in_and_has_no_rows_in() {
    let query = |dialect, negated| Query {
        filter: Group::all(vec![exists(negated, paid(dialect))]),
        ..one(dialect, O, "o", orders(dialect), vec![show(O, "id")])
    };
    let expected = "select o.id
from orders o
where not exists (select 1 from payments pa where pa.order_id = o.id and pa.status = 'paid');";
    for dialect in [
        Dialect::Postgres,
        Dialect::MySql,
        Dialect::MariaDb,
        Dialect::Sqlite,
    ] {
        assert_eq!(sql_of(&query(dialect, true), dialect), expected);
    }
    assert_eq!(
        sql_of(&query(Dialect::SqlServer, false), Dialect::SqlServer),
        expected
            .replace("not exists", "exists")
            .replace("'paid'", "N'paid'")
    );
    let mut long = paid(Dialect::Postgres);
    long.filter
        .items
        .push(test(PA, "amount", compare(Op::Ge, value("100"))));
    let query = Query {
        filter: Group::all(vec![exists(false, long), eq(O, "status", value("new"))]),
        ..one(
            Dialect::Postgres,
            O,
            "o",
            orders(Dialect::Postgres),
            vec![show(O, "id")],
        )
    };
    assert_eq!(
        sql_of(&query, Dialect::Postgres),
        "select o.id
from orders o
where exists (
    select 1
    from payments pa
    where pa.order_id = o.id
      and pa.status = 'paid'
      and pa.amount >= 100
  )
  and o.status = 'new';"
    );
}

#[test]
fn has_rows_in_writes_no_fields_sort_or_limit() {
    let mut inner = paid(Dialect::MySql);
    inner.fields = vec![sorted(grouped(show(PA, "amount"), Grouping::Sum), 0, false)];
    inner.limit = Some(1);
    let query = Query {
        filter: Group::all(vec![exists(false, inner)]),
        ..one(
            Dialect::MySql,
            O,
            "o",
            orders(Dialect::MySql),
            vec![show(O, "id")],
        )
    };
    assert_eq!(
        sql_of(&query, Dialect::MySql),
        "select o.id
from orders o
where exists (select 1 from payments pa where pa.order_id = o.id and pa.status = 'paid');"
    );
}

/// Three levels below the canvas: a subquery in `from`, one in its `from`, a Has rows in.
fn three_levels(dialect: Dialect) -> Query {
    let level3 = Query {
        filter: Group::all(vec![eq(PA, "order_id", column(O, "id"))]),
        ..Query::of_table(SourceId(PA), "pa", payments(dialect))
    };
    let level2 = Query {
        fields: vec![show(O, "id"), show(O, "customer_id")],
        filter: Group::all(vec![exists(false, level3)]),
        ..Query::of_table(SourceId(O), "o", orders(dialect))
    };
    let level1 = Query {
        sources: vec![subquery(10, "po", level2)],
        fields: vec![
            grouped(show(10, "customer_id"), Grouping::GroupBy),
            named(grouped(show(10, "id"), Grouping::Count), "paid_orders"),
        ],
        ..Query::default()
    };
    Query {
        sources: vec![
            source(C, "c", customers(dialect)),
            subquery(11, "x", level1),
        ],
        joins: vec![join(
            11,
            JoinKind::Inner,
            vec![eq(11, "customer_id", column(C, "id"))],
        )],
        fields: vec![show(C, "name"), show(11, "paid_orders")],
        ..Query::default()
    }
}

#[test]
fn three_levels_of_subqueries() {
    assert_eq!(
        sql_of(&three_levels(Dialect::Postgres), Dialect::Postgres),
        "select c.name, x.paid_orders
from customers c
join (
  select po.customer_id, count(po.id) as paid_orders
  from (
    select o.id, o.customer_id
    from orders o
    where exists (select 1 from payments pa where pa.order_id = o.id)
  ) po
  group by po.customer_id
) x on x.customer_id = c.id;"
    );
}

#[test]
fn a_fourth_level_is_too_deep() {
    let mut query = three_levels(Dialect::Postgres);
    let SourceBody::Subquery(level1) = &mut query.sources[1].body else {
        unreachable!()
    };
    let SourceBody::Subquery(level2) = &mut level1.sources[0].body else {
        unreachable!()
    };
    let Condition::Exists { query: level3, .. } = &mut level2.filter.items[0] else {
        unreachable!()
    };
    level3.filter.items.push(exists(
        false,
        Query::of_table(SourceId(20), "pa2", payments(Dialect::Postgres)),
    ));
    let at = |spot| Place {
        path: vec![
            Step::Subquery(SourceId(11)),
            Step::Subquery(SourceId(10)),
            Step::Exists(ConditionAt {
                owner: Owner::Filter,
                path: vec![0],
            }),
        ],
        spot,
    };
    assert_eq!(
        problems_of(&query, Dialect::Postgres),
        vec![Problem {
            at: at(filter_at(&[1])),
            kind: ProblemKind::TooDeep,
        }]
    );
}

// ---- Problems (5.4 h) ----

#[test]
fn a_canvas_without_a_box() {
    let query = Query::default();
    assert_eq!(
        problems_of(&query, Dialect::Postgres),
        vec![
            problem(Spot::Query, ProblemKind::NoTable),
            problem(Spot::Query, ProblemKind::NothingShown),
        ]
    );
}

#[test]
fn boxes_must_be_joined_with_a_condition() {
    let mut query = shop(Dialect::Postgres);
    query.fields = vec![show(OI, "id")];
    query
        .sources
        .push(source(PA, "pa", payments(Dialect::Postgres)));
    query.joins[1].on = Group::default();
    query.joins[2].on = Group::all(vec![eq(C, "status", value("active"))]);
    assert_eq!(
        problems_of(&query, Dialect::Postgres),
        vec![
            problem(Spot::Join(SourceId(O)), ProblemKind::JoinWithoutCondition),
            problem(Spot::Source(SourceId(C)), ProblemKind::NotJoined),
            problem(Spot::Source(SourceId(PA)), ProblemKind::NotJoined),
        ]
    );
}

#[test]
fn a_join_through_a_box_that_is_not_joined_is_not_joined_either() {
    let mut query = shop(Dialect::MySql);
    query.fields = vec![show(OI, "id")];
    query.joins[1].on = Group::all(vec![eq(O, "id", column(C, "id"))]);
    query.joins[2].on = Group::all(vec![eq(C, "id", column(O, "customer_id"))]);
    assert_eq!(
        problems_of(&query, Dialect::MySql),
        vec![
            problem(Spot::Source(SourceId(O)), ProblemKind::NotJoined),
            problem(Spot::Source(SourceId(C)), ProblemKind::NotJoined),
        ]
    );
}

#[test]
fn missing_values_lists_and_typed_sql() {
    let query = Query {
        fields: vec![
            show(O, "id"),
            filtered(hidden(O, "id"), compare(Op::Eq, value(" "))),
            computed("  ", "x"),
            filtered(
                hidden(O, "total"),
                Test::Between {
                    low: value("1"),
                    high: value(""),
                },
            ),
            grouped(
                show(O, "status"),
                Grouping::CountIf(compare(Op::Eq, value(""))),
            ),
        ],
        filter: Group::all(vec![
            test(
                O,
                "id",
                Test::In {
                    values: vec![],
                    negated: false,
                },
            ),
            Condition::Custom(" \n".into()),
            Condition::Group(Group::any(vec![test(
                O,
                "status",
                compare(Op::Like, value("")),
            )])),
        ]),
        ..Query::of_table(SourceId(O), "o", orders(Dialect::Postgres))
    };
    let missing = |text: &str| ProblemKind::Value {
        text: text.to_owned(),
        problem: ValueProblem::Missing,
    };
    assert_eq!(
        problems_of(&query, Dialect::Postgres),
        vec![
            problem(Spot::FieldFilter(1), missing(" ")),
            problem(Spot::Field(2), ProblemKind::EmptyExpression),
            problem(Spot::FieldFilter(3), missing("")),
            problem(Spot::CountIf(4), missing("")),
            problem(filter_at(&[0]), ProblemKind::EmptyList),
            problem(filter_at(&[1]), ProblemKind::EmptyCustom),
            problem(filter_at(&[2, 0]), missing("")),
        ]
    );
}

#[test]
fn values_that_do_not_fit_their_column() {
    let cases: Vec<(&str, &str, ValueProblem)> = vec![
        ("id", "1,5", ValueProblem::NotNumber),
        ("id", "1 000", ValueProblem::NotNumber),
        ("id", "0x1F", ValueProblem::NotNumber),
        ("total", "abc", ValueProblem::NotNumber),
        ("due", "01/02/2026", ValueProblem::NotDate),
        ("due", "2026-02-30", ValueProblem::NotDate),
        ("due", "2026-01-02 10:00", ValueProblem::NotDate),
        ("created_at", "2026-01-02 25:00", ValueProblem::NotDateTime),
        (
            "created_at",
            "2026-01-02 10:00+07:00",
            ValueProblem::NotDateTime,
        ),
        ("created_at", "2026-1-2", ValueProblem::NotDateTime),
        ("paid_at", "2026-01-02 10:00 +7", ValueProblem::NotDateTime),
        ("paid_at", "yesterday", ValueProblem::NotDateTime),
    ];
    for dialect in [Dialect::Postgres, Dialect::MariaDb, Dialect::Sqlite] {
        for (name, typed, expected) in &cases {
            let query = Query {
                filter: Group::all(vec![eq(O, name, value(typed))]),
                ..one(dialect, O, "o", orders(dialect), vec![show(O, "id")])
            };
            assert_eq!(
                problems_of(&query, dialect),
                vec![problem(
                    filter_at(&[0]),
                    ProblemKind::Value {
                        text: (*typed).to_owned(),
                        problem: *expected,
                    }
                )],
                "{dialect:?} {name} {typed}"
            );
        }
    }
    let flag = Query {
        filter: Group::all(vec![eq(C, "vip", value("yes"))]),
        ..one(
            Dialect::SqlServer,
            C,
            "c",
            customers(Dialect::SqlServer),
            vec![show(C, "id")],
        )
    };
    assert_eq!(
        problems_of(&flag, Dialect::SqlServer),
        vec![problem(
            filter_at(&[0]),
            ProblemKind::Value {
                text: "yes".into(),
                problem: ValueProblem::NotBool,
            }
        )]
    );
}

#[test]
fn values_that_fit() {
    for (name, typed) in [
        ("id", "-7"),
        ("total", "1.25"),
        ("total", ".5e-3"),
        ("due", "2024-02-29"),
        ("created_at", "2026-01-02"),
        ("created_at", "2026-01-02 23:59:59.999999"),
        ("created_at", "2026-01-02T08:00"),
        ("paid_at", "2026-01-02 10:00:00Z"),
        ("paid_at", "2026-01-02 10:00-0530"),
        ("paid_at", "2026-01-02 10:00:00 +07:00"),
        ("status", "anything at all"),
    ] {
        let query = Query {
            filter: Group::all(vec![eq(O, name, value(typed))]),
            ..one(
                Dialect::Postgres,
                O,
                "o",
                orders(Dialect::Postgres),
                vec![show(O, "id")],
            )
        };
        assert_eq!(
            problems(&query, &target(Dialect::Postgres)),
            vec![],
            "{name} {typed}"
        );
    }
}

#[test]
fn totals_that_do_not_fit_their_column() {
    let query = |dialect| Query {
        fields: vec![
            grouped(show(O, "status"), Grouping::Sum),
            grouped(show(O, "created_at"), Grouping::Avg),
            grouped(show(O, "total"), Grouping::Month),
            grouped(show(O, "status"), Grouping::Year),
            grouped(show(O, "status"), Grouping::Min),
            grouped(computed("o.status", "s"), Grouping::Sum),
        ],
        ..Query::of_table(SourceId(O), "o", orders(dialect))
    };
    for dialect in ALL {
        assert_eq!(
            problems_of(&query(dialect), dialect),
            vec![
                problem(Spot::Field(0), ProblemKind::NotNumber),
                problem(Spot::Field(1), ProblemKind::NotNumber),
                problem(Spot::Field(2), ProblemKind::NotDate),
                problem(Spot::Field(3), ProblemKind::NotDate),
            ],
            "{dialect:?}"
        );
    }
}

#[test]
fn list_needs_sql_server_2017() {
    let query = Query {
        fields: vec![grouped(show(O, "status"), Grouping::List)],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::SqlServer))
    };
    let at = |version| {
        let target = Target {
            version,
            ..target(Dialect::SqlServer)
        };
        problems(&query, &target)
    };
    assert_eq!(
        at(Some((13, 0))),
        vec![problem(Spot::Field(0), ProblemKind::ListUnsupported)]
    );
    assert_eq!(at(Some((14, 0))), vec![]);
    assert_eq!(at(None), vec![]);
}

#[test]
fn sorting_that_grouping_or_distinct_cannot_keep() {
    let query = Query {
        fields: vec![
            grouped(show(O, "customer_id"), Grouping::GroupBy),
            grouped(show(O, "total"), Grouping::Sum),
            sorted(hidden(O, "created_at"), 0, false),
            sorted(grouped(hidden(O, "status"), Grouping::GroupBy), 1, false),
            sorted(grouped(hidden(O, "id"), Grouping::Max), 2, false),
        ],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::MariaDb))
    };
    assert_eq!(
        problems_of(&query, Dialect::MariaDb),
        vec![problem(Spot::Field(2), ProblemKind::SortNotGrouped)]
    );
    let distinct = Query {
        distinct: true,
        fields: vec![show(O, "status"), sorted(hidden(O, "created_at"), 0, false)],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::Sqlite))
    };
    assert_eq!(
        problems_of(&distinct, Dialect::Sqlite),
        vec![problem(Spot::Field(1), ProblemKind::DistinctSortHidden)]
    );
    let both = Query {
        distinct: true,
        fields: vec![show(O, "status"), grouped(show(O, "id"), Grouping::Count)],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::Postgres))
    };
    assert_eq!(
        problems_of(&both, Dialect::Postgres),
        vec![problem(Spot::Query, ProblemKind::DistinctGrouped)]
    );
}

#[test]
fn result_names_must_be_there_and_differ() {
    let query = Query {
        fields: vec![
            show(O, "status"),
            named(show(O, "total"), "STATUS"),
            computed("o.total * 2", ""),
            computed("o.total * 3", " "),
            named(hidden(O, "id"), "status"),
            grouped(show(O, "id"), Grouping::GroupBy),
            named(grouped(show(O, "id"), Grouping::Count), "ID"),
            computed("1", "Stav účtu"),
            computed("2", "stav účtu"),
        ],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::SqlServer))
    };
    assert_eq!(
        problems_of(&query, Dialect::SqlServer),
        vec![
            problem(Spot::Field(1), ProblemKind::DuplicateName("STATUS".into())),
            problem(Spot::Field(2), ProblemKind::NoName),
            problem(Spot::Field(3), ProblemKind::NoName),
            problem(Spot::Field(6), ProblemKind::DuplicateName("ID".into())),
            problem(
                Spot::Field(8),
                ProblemKind::DuplicateName("stav účtu".into())
            ),
        ]
    );
}

#[test]
fn nothing_shown() {
    let query = Query {
        fields: vec![hidden(O, "id")],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::Postgres))
    };
    assert_eq!(
        problems_of(&query, Dialect::Postgres),
        vec![problem(Spot::Query, ProblemKind::NothingShown)]
    );
}

#[test]
fn offset_needs_a_limit_and_a_sort() {
    let query = |limit, sort: bool| Query {
        limit,
        offset: Some(10),
        fields: vec![if sort {
            sorted(show(O, "id"), 0, false)
        } else {
            show(O, "id")
        }],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::Postgres))
    };
    assert_eq!(
        problems_of(&query(None, false), Dialect::Postgres),
        vec![
            problem(Spot::Offset, ProblemKind::OffsetWithoutLimit),
            problem(Spot::Offset, ProblemKind::OffsetWithoutSort),
        ]
    );
    assert_eq!(
        problems_of(&query(Some(5), false), Dialect::Postgres),
        vec![problem(Spot::Offset, ProblemKind::OffsetWithoutSort)]
    );
    assert_eq!(
        problems(&query(Some(5), true), &target(Dialect::Postgres)),
        vec![]
    );
}

#[test]
fn columns_and_boxes_that_are_gone() {
    let inner = Query {
        fields: vec![show(C, "id"), hidden(C, "country")],
        ..Query::of_table(SourceId(C), "c", customers(Dialect::Postgres))
    };
    let query = Query {
        sources: vec![
            source(O, "o", orders(Dialect::Postgres)),
            subquery(9, "s", inner),
        ],
        joins: vec![join(
            9,
            JoinKind::Inner,
            vec![eq(9, "id", column(O, "customer_id"))],
        )],
        fields: vec![
            show(O, "id"),
            show(9, "country"),
            show(O, "vanished"),
            show(42, "ghost"),
        ],
        filter: Group::all(vec![eq(O, "total", column(9, "missing"))]),
        ..Query::default()
    };
    let gone = |source: u32, column: &str| ProblemKind::ColumnNotFound {
        source: SourceId(source),
        column: column.to_owned(),
    };
    assert_eq!(
        problems_of(&query, Dialect::Postgres),
        vec![
            problem(Spot::Field(1), gone(9, "country")),
            problem(Spot::Field(2), gone(O, "vanished")),
            problem(Spot::Field(3), ProblemKind::UnknownSource),
            problem(filter_at(&[0]), gone(9, "missing")),
        ]
    );
}

#[test]
fn a_subquery_in_from_cannot_see_the_boxes_around_it() {
    let inner = Query {
        fields: vec![show(PA, "order_id")],
        filter: Group::all(vec![eq(PA, "order_id", column(O, "id"))]),
        ..Query::of_table(SourceId(PA), "pa", payments(Dialect::Postgres))
    };
    let query = Query {
        sources: vec![
            source(O, "o", orders(Dialect::Postgres)),
            subquery(9, "s", inner),
        ],
        joins: vec![join(
            9,
            JoinKind::Inner,
            vec![eq(9, "order_id", column(O, "id"))],
        )],
        fields: vec![show(O, "id")],
        ..Query::default()
    };
    assert_eq!(
        problems_of(&query, Dialect::Postgres),
        vec![Problem {
            at: Place {
                path: vec![Step::Subquery(SourceId(9))],
                spot: filter_at(&[0]),
            },
            kind: ProblemKind::UnknownSource,
        }]
    );
}

#[test]
fn aliases_must_be_plain_and_unique_in_the_whole_tree() {
    let mut query = three_levels(Dialect::SqlServer);
    query.sources[0].alias = "PA".into();
    query.sources[1].alias = "select".into();
    query.joins[0].on = Group::all(vec![eq(11, "customer_id", column(C, "id"))]);
    let found = problems_of(&query, Dialect::SqlServer);
    let alias = |problem| ProblemKind::Alias(problem);
    assert_eq!(
        found,
        vec![
            problem(Spot::Source(SourceId(11)), alias(AliasProblem::Reserved)),
            Problem {
                at: Place {
                    path: vec![
                        Step::Subquery(SourceId(11)),
                        Step::Subquery(SourceId(10)),
                        Step::Exists(ConditionAt {
                            owner: Owner::Filter,
                            path: vec![0],
                        }),
                    ],
                    spot: Spot::Source(SourceId(PA)),
                },
                kind: alias(AliasProblem::Taken),
            },
        ]
    );
    let target = target(Dialect::Postgres);
    assert_eq!(check_alias("", &target), Err(AliasProblem::Empty));
    assert_eq!(check_alias("1o", &target), Err(AliasProblem::Invalid));
    assert_eq!(check_alias("o-1", &target), Err(AliasProblem::Invalid));
    assert_eq!(check_alias("říz", &target), Err(AliasProblem::Invalid));
    assert_eq!(check_alias("\"o\"", &target), Err(AliasProblem::Invalid));
    assert_eq!(
        check_alias(&"a".repeat(64), &target),
        Err(AliasProblem::TooLong)
    );
    assert_eq!(check_alias(&"a".repeat(63), &target), Ok(()));
    assert_eq!(check_alias("Order", &target), Err(AliasProblem::Reserved));
    assert_eq!(check_alias("_o2", &target), Ok(()));
}

// ---- Aliases ----

#[test]
fn next_alias_takes_the_first_letters() {
    let query = shop(Dialect::Postgres);
    let target = target(Dialect::Postgres);
    assert_eq!(next_alias(&query, "payments", &target), "p2");
    assert_eq!(next_alias(&query, "order_items", &target), "oi2");
    assert_eq!(next_alias(&query, "shipping addresses", &target), "sa");
    assert_eq!(next_alias(&query, "OrderLines", &target), "ol");
    assert_eq!(next_alias(&query, "HTTPLog", &target), "h");
    assert_eq!(next_alias(&query, "v2Users", &target), "vu");
    assert_eq!(next_alias(&query, "2024_sales", &target), "t2s");
    assert_eq!(next_alias(&query, "káva_horká", &target), "kh");
    assert_eq!(next_alias(&query, "říz", &target), "t");
    assert_eq!(next_alias(&query, "", &target), "t");
    assert_eq!(next_alias(&query, "all_settings", &target), "as2");
    assert_eq!(next_alias(&Query::default(), "orders", &target), "o");
    assert_eq!(
        next_alias(&three_levels(Dialect::Postgres), "pay_accounts", &target),
        "pa2"
    );
}

#[test]
fn rename_alias_changes_typed_sql_by_token() {
    let target = target(Dialect::Postgres);
    let mut query = Query {
        fields: vec![
            show(O, "id"),
            computed("o.total * 2 + O.id + xo.total + s.o.id", "x"),
        ],
        filter: Group::all(vec![
            Condition::Custom("o.status = 'o.x' -- o.y\nand \"o\".id > 0".into()),
            Condition::Group(Group::any(vec![Condition::Custom("o . id > 1".into())])),
            exists(
                false,
                Query {
                    filter: Group::all(vec![Condition::Custom("pa.order_id = o.id".into())]),
                    ..Query::of_table(SourceId(PA), "pa", payments(Dialect::Postgres))
                },
            ),
        ]),
        ..Query::of_table(SourceId(O), "o", orders(Dialect::Postgres))
    };
    assert_eq!(
        rename_alias(&mut query, SourceId(O), "ord", &target),
        Ok(())
    );
    assert_eq!(query.sources[0].alias, "ord");
    assert_eq!(
        query.fields[1].value,
        FieldValue::Expression("ord.total * 2 + ord.id + xo.total + s.o.id".into())
    );
    assert_eq!(
        query.filter.items[0],
        Condition::Custom("ord.status = 'o.x' -- o.y\nand \"o\".id > 0".into())
    );
    assert_eq!(
        query.filter.items[1],
        Condition::Group(Group::any(vec![Condition::Custom("o . id > 1".into())]))
    );
    let Condition::Exists { query: inner, .. } = &query.filter.items[2] else {
        unreachable!()
    };
    assert_eq!(
        inner.filter.items[0],
        Condition::Custom("pa.order_id = ord.id".into())
    );
    assert_eq!(query.fields[0].value, FieldValue::Column(col(O, "id")));

    let before = query.clone();
    assert_eq!(
        rename_alias(&mut query, SourceId(O), "PA", &target),
        Err(AliasProblem::Taken)
    );
    assert_eq!(
        rename_alias(&mut query, SourceId(O), "from", &target),
        Err(AliasProblem::Reserved)
    );
    assert_eq!(
        rename_alias(&mut query, SourceId(O), "o 1", &target),
        Err(AliasProblem::Invalid)
    );
    assert_eq!(
        rename_alias(&mut query, SourceId(O), "", &target),
        Err(AliasProblem::Empty)
    );
    assert_eq!(query, before);
    assert_eq!(
        rename_alias(&mut query, SourceId(O), "ORD", &target),
        Ok(())
    );
    assert_eq!(query.sources[0].alias, "ORD");
    assert_eq!(rename_alias(&mut query, SourceId(77), "z", &target), Ok(()));
}

// ---- Warnings (5.4 s) ----

fn warning(field: usize, source: u32, by: u32) -> Warning {
    Warning {
        at: place(Spot::Field(field)),
        kind: WarningKind::RowsRepeat {
            source: SourceId(source),
            by: SourceId(by),
        },
    }
}

fn orders_and_customers(fields: Vec<Field>) -> Query {
    Query {
        sources: vec![
            source(O, "o", orders(Dialect::Postgres)),
            source(C, "c", customers(Dialect::Postgres)),
        ],
        joins: vec![join(
            C,
            JoinKind::Inner,
            vec![eq(C, "id", column(O, "customer_id"))],
        )],
        fields,
        ..Query::default()
    }
}

fn warnings_of(query: &Query) -> Vec<Warning> {
    warnings(query, &target(Dialect::Postgres))
}

#[test]
fn a_join_by_the_primary_key_repeats_the_other_side() {
    let query = orders_and_customers(vec![
        grouped(show(C, "country"), Grouping::GroupBy),
        grouped(show(O, "total"), Grouping::Sum),
        grouped(show(C, "id"), Grouping::Count),
        grouped(show(C, "id"), Grouping::CountDistinct),
        grouped(show(C, "created_at"), Grouping::Min),
        grouped(show(C, "created_at"), Grouping::Max),
        grouped(show(C, "id"), Grouping::Avg),
        grouped(show(C, "name"), Grouping::List),
        grouped(
            show(C, "status"),
            Grouping::CountIf(compare(Op::Eq, value("x"))),
        ),
        grouped(show(C, "id"), Grouping::Sum),
    ]);
    assert_eq!(
        warnings_of(&query),
        vec![
            warning(2, C, O),
            warning(6, C, O),
            warning(7, C, O),
            warning(8, C, O),
            warning(9, C, O),
        ]
    );
}

#[test]
fn joins_by_unique_keys_partial_keys_and_no_keys() {
    let items = |on: Vec<Condition>, keys: &[&[&str]]| {
        let mut table = order_items(Dialect::Postgres);
        table.unique_keys = keys
            .iter()
            .map(|key| key.iter().map(|c| (*c).to_owned()).collect())
            .collect();
        Query {
            sources: vec![
                source(O, "o", orders(Dialect::Postgres)),
                source(OI, "oi", table),
            ],
            joins: vec![join(OI, JoinKind::Inner, on)],
            fields: vec![
                grouped(show(O, "total"), Grouping::Sum),
                grouped(show(OI, "quantity"), Grouping::Sum),
            ],
            ..Query::default()
        }
    };
    let whole = vec![
        eq(OI, "order_id", column(O, "id")),
        eq(OI, "product_id", value("7")),
    ];
    assert_eq!(
        warnings_of(&items(whole.clone(), &[&["id"]])),
        vec![warning(0, O, OI)]
    );
    let both = vec![
        eq(OI, "order_id", column(O, "id")),
        eq(OI, "product_id", column(O, "customer_id")),
    ];
    assert_eq!(
        warnings_of(&items(both, &[&["order_id", "product_id"]])),
        vec![],
        "o.id covers the key of orders, oi's two columns the unique key of order_items",
    );
    assert_eq!(
        warnings_of(&items(whole.clone(), &[&["order_id", "product_id"]])),
        vec![warning(0, O, OI)],
        "a value does not count towards a key",
    );
    assert_eq!(
        warnings_of(&items(whole.clone(), &[])),
        vec![warning(0, O, OI)]
    );
    let or = vec![Condition::Group(Group::any(vec![
        eq(OI, "id", column(O, "id")),
        eq(OI, "order_id", column(O, "id")),
    ]))];
    assert_eq!(
        warnings_of(&items(or, &[&["id"]])),
        vec![warning(0, O, OI), warning(1, OI, O)]
    );
    let by_key = vec![eq(OI, "id", column(O, "id"))];
    assert_eq!(warnings_of(&items(by_key, &[&["id"]])), vec![]);
}

#[test]
fn unique_keys_leave_out_partial_and_expression_indexes() {
    let column = |name: &str| ColumnInfo {
        name: name.into(),
        type_name: "integer".into(),
        ..ColumnInfo::default()
    };
    let index = |name: &str, columns: &[&str], unique, predicate: Option<&str>, usable| IndexInfo {
        name: name.into(),
        columns: columns.iter().map(|c| (*c).to_owned()).collect(),
        unique,
        usable,
        predicate: predicate.map(str::to_owned),
        ..IndexInfo::default()
    };
    let details = RelationDetails {
        columns: vec![column("id"), column("code"), column("a"), column("b")],
        indexes: vec![
            index("pk", &["id"], true, None, true),
            index(
                "code_live",
                &["code"],
                true,
                Some("deleted_at is null"),
                true,
            ),
            index("lower_code", &["lower(code)"], true, None, true),
            index("ab", &["a", "b"], true, None, true),
            index("b_off", &["b"], true, None, false),
            index("a_plain", &["a"], false, None, true),
        ],
        keys: vec![
            KeyInfo {
                name: Some("pk".into()),
                kind: KeyKind::Primary,
                columns: vec!["id".into()],
            },
            KeyInfo {
                name: Some("u_b_a".into()),
                kind: KeyKind::Unique,
                columns: vec!["b".into(), "a".into()],
            },
        ],
    };
    assert_eq!(
        unique_keys(&details),
        vec![
            vec!["id".to_owned()],
            vec!["b".to_owned(), "a".to_owned()],
            vec!["a".to_owned(), "b".to_owned()],
        ]
    );
}

#[test]
fn each_side_of_a_chain_repeats_by_the_join_that_fans_out() {
    let query = Query {
        sources: vec![
            source(C, "c", customers(Dialect::Postgres)),
            source(O, "o", orders(Dialect::Postgres)),
            source(OI, "oi", order_items(Dialect::Postgres)),
            source(PA, "pa", payments(Dialect::Postgres)),
        ],
        joins: vec![
            join(
                O,
                JoinKind::Left,
                vec![eq(O, "customer_id", column(C, "id"))],
            ),
            join(
                OI,
                JoinKind::Left,
                vec![eq(OI, "order_id", column(O, "id"))],
            ),
            join(
                PA,
                JoinKind::Left,
                vec![eq(PA, "order_id", column(O, "id"))],
            ),
        ],
        fields: vec![
            grouped(show(C, "id"), Grouping::Count),
            grouped(show(O, "total"), Grouping::Sum),
            grouped(show(OI, "quantity"), Grouping::Sum),
            grouped(show(PA, "amount"), Grouping::Sum),
            grouped(
                computed("sum(pa.amount) / count(distinct OI.id)", "ratio"),
                Grouping::Avg,
            ),
            grouped(computed("1 + 1", "two"), Grouping::Sum),
        ],
        ..Query::default()
    };
    assert_eq!(
        warnings_of(&query),
        vec![
            warning(0, C, O),
            warning(1, O, OI),
            warning(2, OI, PA),
            warning(3, PA, OI),
            warning(4, PA, OI),
        ]
    );
}

#[test]
fn a_subquery_is_unique_by_its_groups_or_its_distinct_rows() {
    let per_customer = |group: Grouping, distinct: bool| Query {
        distinct,
        fields: vec![
            grouped(named(show(O, "customer_id"), "cid"), group.clone()),
            if group == Grouping::None {
                show(O, "status")
            } else {
                named(grouped(show(O, "total"), Grouping::Sum), "spent")
            },
        ],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::Postgres))
    };
    let outer = |inner: Query| Query {
        sources: vec![
            source(C, "c", customers(Dialect::Postgres)),
            subquery(9, "s", inner),
        ],
        joins: vec![join(
            9,
            JoinKind::Inner,
            vec![eq(9, "cid", column(C, "id"))],
        )],
        fields: vec![grouped(show(C, "id"), Grouping::Count)],
        ..Query::default()
    };
    assert_eq!(
        warnings_of(&outer(per_customer(Grouping::GroupBy, false))),
        vec![]
    );
    assert_eq!(
        warnings_of(&outer(per_customer(Grouping::None, false))),
        vec![warning(0, C, 9)]
    );
    assert_eq!(
        warnings_of(&outer(per_customer(Grouping::None, true))),
        vec![warning(0, C, 9)],
        "distinct (cid, status) is not unique by cid alone",
    );
    let mut one_column = per_customer(Grouping::None, true);
    one_column.fields.truncate(1);
    assert_eq!(warnings_of(&outer(one_column)), vec![]);
    let mut hidden_key = per_customer(Grouping::GroupBy, false);
    hidden_key
        .fields
        .push(grouped(hidden(O, "status"), Grouping::GroupBy));
    assert_eq!(warnings_of(&outer(hidden_key)), vec![warning(0, C, 9)]);
    let mut single_row = per_customer(Grouping::GroupBy, false);
    single_row.fields.remove(0);
    let one_row = Query {
        joins: vec![join(
            9,
            JoinKind::Inner,
            vec![test(9, "spent", compare(Op::Gt, column(C, "id")))],
        )],
        ..outer(single_row)
    };
    assert_eq!(warnings_of(&one_row), vec![]);
}

/// `select p.id from products p where …` has one row per product.
#[test]
fn a_plain_subquery_of_one_table_is_unique_by_a_key_it_shows() {
    let tea = |fields: Vec<Field>| Query {
        fields,
        filter: Group::all(vec![eq(P, "category", value("Tea"))]),
        ..Query::of_table(SourceId(P), "p", products(Dialect::Postgres))
    };
    let outer = |inner: Query, key: &str| Query {
        sources: vec![
            source(OI, "oi", order_items(Dialect::Postgres)),
            subquery(9, "sq", inner),
        ],
        joins: vec![join(
            9,
            JoinKind::Inner,
            vec![eq(9, key, column(OI, "product_id"))],
        )],
        fields: vec![
            grouped(show(OI, "order_id"), Grouping::GroupBy),
            grouped(show(OI, "quantity"), Grouping::Sum),
        ],
        ..Query::default()
    };
    let repeats = vec![warning(1, OI, 9)];
    assert_eq!(warnings_of(&outer(tea(vec![show(P, "id")]), "id")), vec![]);
    assert_eq!(
        warnings_of(&outer(tea(vec![named(show(P, "id"), "pid")]), "pid")),
        vec![],
        "the key under another name"
    );
    assert_eq!(
        warnings_of(&outer(tea(vec![show(P, "name"), show(P, "id")]), "id")),
        vec![],
        "more columns than the key"
    );
    let distinct = Query {
        distinct: true,
        ..tea(vec![show(P, "id"), show(P, "name")])
    };
    assert_eq!(
        warnings_of(&outer(distinct, "id")),
        vec![],
        "distinct rows that show the key are unique by it alone"
    );
    assert_eq!(
        warnings_of(&outer(tea(vec![show(P, "category")]), "category")),
        repeats,
        "a column that is no key"
    );
    assert_eq!(
        warnings_of(&outer(tea(vec![hidden(P, "id")]), "id")),
        repeats,
        "a key that is not shown"
    );
    assert_eq!(
        warnings_of(&outer(tea(vec![computed("p.id", "id")]), "id")),
        repeats,
        "a computed column is not the key"
    );
    let with_join = Query {
        sources: vec![
            source(P, "p", products(Dialect::Postgres)),
            source(OI, "oi2", order_items(Dialect::Postgres)),
        ],
        joins: vec![join(
            OI,
            JoinKind::Inner,
            vec![eq(OI, "product_id", column(P, "id"))],
        )],
        ..tea(vec![show(P, "id")])
    };
    assert_eq!(
        warnings_of(&outer(with_join, "id")),
        repeats,
        "a join inside may repeat the key"
    );
    let items = |fields: Vec<Field>| Query {
        fields,
        ..Query::of_table(SourceId(OI), "i", order_items(Dialect::Postgres))
    };
    let by_order = |inner: Query, on: Vec<Condition>| Query {
        sources: vec![
            source(O, "o", orders(Dialect::Postgres)),
            subquery(9, "sq", inner),
        ],
        joins: vec![join(9, JoinKind::Inner, on)],
        fields: vec![grouped(show(O, "total"), Grouping::Sum)],
        ..Query::default()
    };
    assert_eq!(
        warnings_of(&by_order(
            items(vec![show(OI, "order_id"), show(OI, "product_id")]),
            vec![
                eq(9, "order_id", column(O, "id")),
                eq(9, "product_id", column(O, "lines")),
            ]
        )),
        vec![],
        "a key of two columns"
    );
    assert_eq!(
        warnings_of(&by_order(
            items(vec![show(OI, "order_id")]),
            vec![eq(9, "order_id", column(O, "id"))]
        )),
        vec![warning(0, O, 9)],
        "half of a key of two columns"
    );
    let nested = Query {
        sources: vec![subquery(10, "sq2", tea(vec![show(P, "id")]))],
        fields: vec![show(10, "id")],
        ..Query::default()
    };
    assert_eq!(
        warnings_of(&outer(nested, "id")),
        vec![],
        "a subquery of a subquery that shows the key"
    );
}

#[test]
fn warnings_inside_subqueries_carry_their_path_and_has_rows_in_repeats_nothing() {
    let inner = Query {
        fields: vec![
            grouped(named(show(O, "id"), "oid"), Grouping::GroupBy),
            grouped(show(C, "id"), Grouping::Count),
        ],
        ..orders_and_customers(vec![])
    };
    let query = Query {
        sources: vec![subquery(9, "s", inner)],
        fields: vec![show(9, "oid")],
        filter: Group::all(vec![exists(false, orders_and_customers(vec![]))]),
        ..Query::default()
    };
    let mut renumbered = query.clone();
    if let Condition::Exists { query, .. } = &mut renumbered.filter.items[0] {
        query.sources[0].id = SourceId(30);
        query.sources[1].id = SourceId(31);
        query.joins[0] = join(
            31,
            JoinKind::Inner,
            vec![eq(31, "id", column(30, "customer_id"))],
        );
        query.fields = vec![grouped(show(31, "id"), Grouping::Count)];
    }
    assert_eq!(
        warnings_of(&renumbered),
        vec![
            Warning {
                at: Place {
                    path: vec![Step::Subquery(SourceId(9))],
                    spot: Spot::Field(1),
                },
                kind: WarningKind::RowsRepeat {
                    source: SourceId(C),
                    by: SourceId(O),
                },
            },
            Warning {
                at: Place {
                    path: vec![Step::Exists(ConditionAt {
                        owner: Owner::Filter,
                        path: vec![0],
                    })],
                    spot: Spot::Field(0),
                },
                kind: WarningKind::RowsRepeat {
                    source: SourceId(31),
                    by: SourceId(30),
                },
            },
        ]
    );
}

// ---- Drift, output columns, target ----

fn details(columns: &[(&str, &str)]) -> RelationDetails {
    RelationDetails {
        columns: columns
            .iter()
            .map(|(name, type_name)| ColumnInfo {
                name: (*name).into(),
                type_name: (*type_name).into(),
                ..ColumnInfo::default()
            })
            .collect(),
        indexes: vec![],
        keys: vec![KeyInfo {
            name: None,
            kind: KeyKind::Primary,
            columns: vec!["id".into()],
        }],
    }
}

#[test]
fn drift_reads_tables_again_and_reports_what_is_gone() {
    let saved = |table: Table| Table {
        columns: table.columns[..2].to_vec(),
        unique_keys: vec![],
        ..table
    };
    let mut query = Query {
        sources: vec![
            source(O, "o", saved(orders(Dialect::Postgres))),
            source(C, "c", saved(customers(Dialect::Postgres))),
        ],
        joins: vec![join(
            C,
            JoinKind::Inner,
            vec![eq(C, "id", column(O, "customer_id"))],
        )],
        fields: vec![
            show(O, "id"),
            grouped(show(O, "customer_id"), Grouping::Sum),
            show(C, "name"),
        ],
        ..Query::default()
    };
    let mut asked = Vec::new();
    let found = drift(&mut query, &target(Dialect::Postgres), |namespace, name| {
        asked.push(format!("{namespace}.{name}"));
        match name {
            "orders" => Some(details(&[
                ("id", "integer"),
                ("customer_id", "text"),
                ("note", "text"),
            ])),
            _ => None,
        }
    });
    assert_eq!(asked, ["public.orders", "public.customers"]);
    assert_eq!(
        found,
        vec![problem(
            Spot::Source(SourceId(C)),
            ProblemKind::TableNotFound
        )]
    );
    let SourceBody::Table(orders) = &query.sources[0].body else {
        unreachable!()
    };
    assert_eq!(orders.columns.len(), 3);
    assert_eq!(orders.unique_keys, vec![vec!["id".to_owned()]]);
    assert!(!orders.missing);
    assert_eq!(
        problems(&query, &target(Dialect::Postgres)),
        vec![
            problem(Spot::Source(SourceId(C)), ProblemKind::TableNotFound),
            problem(Spot::Field(1), ProblemKind::NotNumber),
        ]
    );

    let found = drift(
        &mut query,
        &target(Dialect::Postgres),
        |_, name| match name {
            "orders" => Some(details(&[("id", "integer")])),
            _ => Some(details(&[("id", "integer"), ("name", "text")])),
        },
    );
    let gone = ProblemKind::ColumnNotFound {
        source: SourceId(O),
        column: "customer_id".into(),
    };
    assert_eq!(
        found,
        vec![
            problem(
                Spot::Condition(ConditionAt {
                    owner: Owner::Join(SourceId(C)),
                    path: vec![0],
                }),
                gone.clone()
            ),
            problem(Spot::Field(1), gone),
        ]
    );
    let SourceBody::Table(customers) = &query.sources[1].body else {
        unreachable!()
    };
    assert!(!customers.missing);
}

#[test]
fn output_columns_are_the_shown_rows_with_their_kind() {
    let query = Query {
        fields: vec![
            show(O, "id"),
            hidden(O, "status"),
            named(show(O, "created_at"), "at"),
            grouped(show(O, "created_at"), Grouping::Month),
            grouped(show(O, "id"), Grouping::Count),
            grouped(show(O, "status"), Grouping::List),
            grouped(show(O, "status"), Grouping::Max),
            computed("o.total * 2", "doubled"),
        ],
        ..Query::of_table(SourceId(O), "o", orders(Dialect::SqlServer))
    };
    let out = |name: &str, kind, type_name: &str| OutputColumn {
        name: name.into(),
        kind,
        type_name: type_name.into(),
    };
    assert_eq!(
        output_columns(&query, Dialect::SqlServer),
        vec![
            out("id", ValueKind::Number, "int"),
            out("at", ValueKind::DateTime, "datetime2"),
            out("created_at_month", ValueKind::Date, ""),
            out("count_id", ValueKind::Number, "int"),
            out("list_status", ValueKind::Text, ""),
            out("max_status", ValueKind::Text, "nvarchar(100)"),
            out("doubled", ValueKind::Unknown, ""),
        ]
    );
}

#[test]
fn target_reads_the_server() {
    let server = |product: &str, version: &str| ServerInfo {
        product: product.into(),
        version: version.into(),
        tls: None,
    };
    let of = |kind, info: Option<ServerInfo>| Target::of(kind, info.as_ref(), "x");
    assert_eq!(
        of(DbKind::SqlServer, Some(server("SQL Server", "16.0.4315.2"))),
        Some(Target {
            dialect: Dialect::SqlServer,
            version: Some((16, 0)),
            default_namespace: "x".into(),
        })
    );
    assert_eq!(
        of(
            DbKind::MySql,
            Some(server("MariaDB", "11.8.3-MariaDB-ubu2404"))
        )
        .map(|target| (target.dialect, target.version)),
        Some((Dialect::MariaDb, Some((11, 8))))
    );
    assert_eq!(
        of(DbKind::MySql, Some(server("MySQL", "8.4.13"))).map(|target| target.dialect),
        Some(Dialect::MySql)
    );
    assert_eq!(of(DbKind::MySql, None), None);
    assert_eq!(
        of(DbKind::Postgres, Some(server("PostgreSQL", "devel"))).map(|target| target.version),
        Some(None)
    );
    assert_eq!(
        of(DbKind::Postgres, None).map(|target| (target.dialect, target.version)),
        Some((Dialect::Postgres, None))
    );
}

#[test]
fn value_kinds_of_server_types() {
    use Dialect::*;
    for (type_name, dialect, kind) in [
        ("integer", Postgres, ValueKind::Number),
        ("numeric(12,2)", Postgres, ValueKind::Number),
        ("character varying(40)", Postgres, ValueKind::Text),
        (
            "timestamp(3) without time zone",
            Postgres,
            ValueKind::DateTime,
        ),
        ("timestamp with time zone", Postgres, ValueKind::Instant),
        ("timestamp(3) with time zone", Postgres, ValueKind::Instant),
        ("integer[]", Postgres, ValueKind::Other),
        ("boolean", Postgres, ValueKind::Bool),
        ("jsonb", Postgres, ValueKind::Other),
        ("tinyint(1)", MySql, ValueKind::Bool),
        ("tinyint(4)", MySql, ValueKind::Number),
        ("bigint unsigned", MariaDb, ValueKind::Number),
        ("timestamp", MySql, ValueKind::Instant),
        ("datetime(6)", MariaDb, ValueKind::DateTime),
        ("enum('a','b')", MySql, ValueKind::Text),
        ("year", MySql, ValueKind::Number),
        ("bit", SqlServer, ValueKind::Bool),
        ("datetimeoffset(7)", SqlServer, ValueKind::Instant),
        ("smalldatetime", SqlServer, ValueKind::DateTime),
        ("uniqueidentifier", SqlServer, ValueKind::Text),
        ("VARCHAR(20)", Sqlite, ValueKind::Text),
        ("DATETIME", Sqlite, ValueKind::DateTime),
        ("DATE", Sqlite, ValueKind::Date),
        ("BIGINT", Sqlite, ValueKind::Number),
        ("", Sqlite, ValueKind::Other),
    ] {
        assert_eq!(
            value_kind(type_name, dialect),
            kind,
            "{dialect:?} {type_name}"
        );
    }
}

#[test]
fn a_cloned_query_is_equal_until_changed() {
    let query = units_by_country(Dialect::Postgres, true);
    let mut copy = query.clone();
    assert_eq!(copy, query);
    copy.fields[0].show = false;
    assert_ne!(copy, query);
    assert_eq!(query.max_id(), Some(SourceId(PA)));
}

// ---- Time ----

fn wide(dialect: Dialect, name: &str) -> Table {
    let mut table = table(dialect, name, &[("id", T::Int)], &[&["id"]]);
    for n in 1..50 {
        let t = [T::Bool, T::Int, T::Text, T::Dec, T::Stamp][n % 5];
        table.columns.push(SourceColumn {
            name: format!("column_{n}"),
            type_name: type_name(t, dialect).to_owned(),
        });
    }
    table
}

/// Ten tables of fifty columns, three levels of subqueries, every part of the Result box used.
fn large(dialect: Dialect) -> Query {
    let level3 = Query {
        filter: Group::all(vec![
            eq(30, "column_1", column(20, "id")),
            eq(30, "column_2", value("x'y")),
        ]),
        ..Query::of_table(SourceId(30), "l3", wide(dialect, "level_three"))
    };
    let level2 = Query {
        fields: (1..30).map(|n| show(20, &format!("column_{n}"))).collect(),
        filter: Group::all(vec![exists(false, level3)]),
        ..Query::of_table(SourceId(20), "l2", wide(dialect, "level_two"))
    };
    let mut level1 = Query {
        sources: vec![
            source(10, "l1", wide(dialect, "level_one")),
            subquery(11, "s2", level2),
        ],
        joins: vec![join(
            11,
            JoinKind::Left,
            vec![eq(11, "column_1", column(10, "id"))],
        )],
        fields: vec![grouped(show(10, "column_1"), Grouping::GroupBy)],
        ..Query::default()
    };
    for n in [3, 8, 13] {
        level1
            .fields
            .push(grouped(show(11, &format!("column_{n}")), Grouping::Sum));
    }
    let mut query = Query {
        sources: vec![source(1, "t1", wide(dialect, "table_1"))],
        limit: Some(100),
        offset: Some(200),
        ..Query::default()
    };
    for id in 2..=7 {
        query.sources.push(source(
            id,
            &format!("t{id}"),
            wide(dialect, &format!("table_{id}")),
        ));
        query.joins.push(join(
            id,
            JoinKind::Left,
            vec![
                eq(id, "column_1", column(id - 1, "id")),
                test(id, "column_2", compare(Op::Like, value("a%"))),
            ],
        ));
    }
    query.sources.push(subquery(8, "s1", level1));
    query.joins.push(join(
        8,
        JoinKind::Inner,
        vec![eq(8, "column_1", column(1, "id"))],
    ));
    for id in 1..=7 {
        let name = |what: &str| format!("t{id}_{what}");
        query.fields.push(sorted(
            named(
                grouped(show(id, "column_1"), Grouping::GroupBy),
                &name("key"),
            ),
            id,
            false,
        ));
        query.fields.push(named(
            grouped(show(id, "column_3"), Grouping::Max),
            &name("max"),
        ));
        query.fields.push(filtered(
            named(
                grouped(show(id, "column_2"), Grouping::CountDistinct),
                &name("kinds"),
            ),
            compare(Op::Gt, value("1")),
        ));
        query.fields.push(filtered(
            hidden(id, "column_4"),
            Test::Between {
                low: value("2026-01-01"),
                high: value("2026-12-31 23:59"),
            },
        ));
    }
    query.fields.push(named(
        grouped(show(8, "column_1"), Grouping::GroupBy),
        "s1_key",
    ));
    query.filter = Group::all(
        (1..=7)
            .map(|id| {
                Condition::Group(Group::any(vec![
                    test(
                        id,
                        "column_1",
                        Test::In {
                            values: (0..20).map(|n| n.to_string()).collect(),
                            negated: false,
                        },
                    ),
                    test(id, "column_2", Test::Null { negated: true }),
                ]))
            })
            .collect(),
    );
    query
}

/// `cargo test --release -p qd-sql --test visual -- --ignored --nocapture`: below 1 ms, so Show
/// SQL can follow every change on the canvas.
#[test]
#[ignore = "timing; run in release"]
fn time_on_a_large_canvas() {
    for dialect in ALL {
        let query = large(dialect);
        let target = target(dialect);
        let text = sql(&query, &target).expect("complete");
        if std::env::var_os("QD_SHOW").is_some() {
            eprintln!("{text}");
        }
        let time = |run: &dyn Fn()| {
            (0..50)
                .map(|_| {
                    let started = std::time::Instant::now();
                    run();
                    started.elapsed()
                })
                .min()
                .unwrap_or_default()
        };
        let statement = time(&|| {
            sql(&query, &target).unwrap();
        });
        let found = time(&|| {
            warnings(&query, &target);
        });
        eprintln!(
            "{dialect:?}: {} lines, sql {:.3} ms, warnings {:.3} ms",
            text.lines().count(),
            statement.as_secs_f64() * 1000.0,
            found.as_secs_f64() * 1000.0
        );
        assert!(
            statement.as_secs_f64() < 0.001,
            "{dialect:?}: {statement:?}"
        );
    }
}
