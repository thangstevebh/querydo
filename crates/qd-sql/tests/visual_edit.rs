//! Changes of a Visual canvas: boxes joined by their foreign keys or by two columns, and removed
//! with everything that uses them.

use std::collections::{HashMap, HashSet};

use qd_core::{KeyInfo, KeyKind, Reference};
use qd_sql::Dialect;
use qd_sql::visual::{
    ColumnRef, Condition, Field, Group, Grouping, Join, JoinKind, Link, Op, Operand, ProblemKind,
    Query, Sort, SourceColumn, SourceId, Spot, Table, Target, Test, add_linked, add_table, connect,
    hanging_from, is_ticked, links, problems, remove_field, remove_source, set_sort, sql, tick,
};

fn target() -> Target {
    Target {
        dialect: Dialect::Postgres,
        version: Some((18, 1)),
        default_namespace: "public".to_owned(),
    }
}

fn table(name: &str, columns: &[&str]) -> Table {
    Table {
        namespace: "public".to_owned(),
        name: name.to_owned(),
        columns: columns
            .iter()
            .map(|name| SourceColumn {
                name: (*name).to_owned(),
                type_name: "integer".to_owned(),
            })
            .collect(),
        ..Table::default()
    }
}

fn orders() -> Table {
    table("orders", &["id", "customer_id", "total"])
}

fn customers() -> Table {
    table("customers", &["id", "referrer_id", "country"])
}

fn order_items() -> Table {
    table("order_items", &["id", "order_id", "product_id"])
}

fn col(source: SourceId, column: &str) -> ColumnRef {
    ColumnRef::new(source, column)
}

fn foreign(columns: &[&str], table: &str, to: &[&str]) -> KeyInfo {
    KeyInfo {
        name: None,
        kind: KeyKind::Foreign {
            namespace: "public".to_owned(),
            relation: table.to_owned(),
            columns: owned(to),
            on_delete: None,
            on_update: None,
            deferrable: None,
            enforced: None,
            validated: None,
        },
        columns: owned(columns),
    }
}

fn reference(table: &str, columns: &[&str], referenced: &[&str]) -> Reference {
    Reference {
        name: None,
        namespace: "public".to_owned(),
        relation: table.to_owned(),
        columns: owned(columns),
        referenced: owned(referenced),
        on_delete: None,
        on_update: None,
    }
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// Orders with its customer and its items, and the keys between customers.
#[derive(Default)]
struct Keys(HashMap<String, (Vec<KeyInfo>, Vec<Reference>)>);

impl Keys {
    fn shop() -> Self {
        let mut keys = HashMap::new();
        keys.insert(
            "orders".to_owned(),
            (
                vec![foreign(&["customer_id"], "customers", &["id"])],
                vec![
                    reference("order_items", &["order_id"], &["id"]),
                    reference("payments", &["order_id"], &["id"]),
                ],
            ),
        );
        keys.insert(
            "customers".to_owned(),
            (
                vec![foreign(&["referrer_id"], "customers", &["id"])],
                vec![
                    reference("customers", &["referrer_id"], &["id"]),
                    reference("orders", &["customer_id"], &["id"]),
                ],
            ),
        );
        Self(keys)
    }

    fn links(&self, query: &Query) -> Vec<Link> {
        links(query, |table| {
            self.0
                .get(&table.name)
                .map_or((&[], &[]), |(keys, references)| (keys, references))
        })
    }

    fn shown(&self, query: &Query) -> Vec<String> {
        self.links(query)
            .iter()
            .map(|link| {
                let alias = &query.source(link.source).unwrap().alias;
                let way = if link.outgoing { "->" } else { "<-" };
                let columns: Vec<String> = link
                    .columns
                    .iter()
                    .map(|(here, there)| format!("{here}={there}"))
                    .collect();
                format!("{alias} {way} {} {}", link.table, columns.join(","))
            })
            .collect()
    }
}

/// Orders as the base table.
fn canvas() -> (Query, SourceId) {
    let id = SourceId(1);
    let mut query = Query::of_table(id, "o", orders());
    query.fields.push(Field::of_column(col(id, "id")));
    (query, id)
}

fn text(query: &Query) -> String {
    sql(query, &target()).unwrap_or_else(|problems| panic!("{problems:?}"))
}

fn loose(query: &Query) -> HashSet<SourceId> {
    problems(query, &target())
        .into_iter()
        .filter_map(|problem| match (problem.at.spot, problem.kind) {
            (Spot::Source(id), ProblemKind::NotJoined) => Some(id),
            _ => None,
        })
        .collect()
}

#[test]
fn links_go_both_ways_and_stop_at_a_key_a_join_follows() {
    let keys = Keys::shop();
    let (mut query, o) = canvas();
    assert_eq!(
        keys.shown(&query),
        [
            "o -> customers customer_id=id",
            "o <- order_items id=order_id",
            "o <- payments id=order_id"
        ]
    );

    let link = keys.links(&query).remove(0);
    let c = add_linked(&mut query, &link, customers(), &target());
    assert_eq!(query.source(c).unwrap().alias, "c");
    assert_eq!(
        keys.shown(&query),
        [
            "o <- order_items id=order_id",
            "o <- payments id=order_id",
            // A customer has the one that referred it, and the ones it referred.
            "c -> customers referrer_id=id",
            "c <- customers id=referrer_id"
        ]
    );
    assert_eq!(
        text(&query),
        "select o.id\nfrom orders o\njoin customers c on c.id = o.customer_id;"
    );

    // A second copy through the other key; the first one keeps its way out.
    let link = keys.links(&query).remove(2);
    let referrer = add_linked(&mut query, &link, customers(), &target());
    assert_eq!(query.source(referrer).unwrap().alias, "c2");
    assert_eq!(
        text(&query),
        "select o.id\nfrom orders o\njoin customers c on c.id = o.customer_id\n\
         join customers c2 on c2.id = c.referrer_id;"
    );
    assert!(
        !remove_source(&mut query, o),
        "the base table stays whatever hangs from it"
    );
}

#[test]
fn a_key_of_two_columns_joins_on_both() {
    let mut keys = Keys::default();
    keys.0.insert(
        "lines".to_owned(),
        (
            vec![
                foreign(&["region", "number"], "invoices", &["region", "no"]),
                // A server that says only half of a key says nothing of use.
                foreign(&["region", "number"], "broken", &["region"]),
                foreign(&[], "empty", &[]),
            ],
            vec![],
        ),
    );
    let mut query = Query::of_table(SourceId(1), "l", table("lines", &["region", "number"]));
    tick(&mut query, &col(SourceId(1), "region"), true);
    assert_eq!(
        keys.shown(&query),
        ["l -> invoices region=region,number=no"]
    );
    let link = keys.links(&query).remove(0);
    add_linked(
        &mut query,
        &link,
        table("invoices", &["region", "no"]),
        &target(),
    );
    assert!(keys.shown(&query).is_empty());
    assert_eq!(
        text(&query),
        "select l.region\nfrom lines l\n\
         join invoices i on i.region = l.region and i.no = l.number;"
    );
    // With one of its conditions gone, the key is not followed any more.
    query.joins[0].on.items.pop();
    assert_eq!(keys.shown(&query).len(), 1);
}

#[test]
fn two_columns_join_their_boxes_whichever_is_dragged() {
    for from_new in [true, false] {
        let (mut query, o) = canvas();
        let c = add_table(&mut query, customers(), &target());
        assert_eq!(loose(&query), HashSet::from([c]));
        let (new, old) = (col(c, "id"), col(o, "customer_id"));
        let joined = if from_new {
            connect(&mut query, &new, &old)
        } else {
            connect(&mut query, &old, &new)
        };
        assert_eq!(joined, Some(c));
        assert_eq!(
            text(&query),
            "select o.id\nfrom orders o\njoin customers c on c.id = o.customer_id;"
        );
        // Once more is the same condition; other columns are one more.
        connect(&mut query, &old, &new);
        assert_eq!(query.joins[0].on.items.len(), 1);
        connect(&mut query, &col(o, "total"), &col(c, "country"));
        assert_eq!(
            text(&query),
            "select o.id\nfrom orders o\n\
             join customers c on c.id = o.customer_id and c.country = o.total;"
        );
    }
}

#[test]
fn columns_of_one_box_or_of_none_join_nothing() {
    let (mut query, o) = canvas();
    let before = query.clone();
    assert_eq!(
        connect(&mut query, &col(o, "id"), &col(o, "customer_id")),
        None
    );
    assert_eq!(
        connect(&mut query, &col(o, "id"), &col(SourceId(9), "id")),
        None
    );
    assert_eq!(
        connect(&mut query, &col(SourceId(9), "id"), &col(o, "id")),
        None
    );
    assert_eq!(query, before);
}

/// Two loose boxes joined to each other, then to the base through either: the join between them
/// turns around when it has to, and a Left join becomes the same one read from its other side.
#[test]
fn boxes_joined_before_the_base_hang_from_the_one_that_reaches_it() {
    for through_first in [true, false] {
        let (mut query, o) = canvas();
        let i = add_table(&mut query, order_items(), &target());
        let p = add_table(&mut query, table("products", &["id"]), &target());
        assert_eq!(
            connect(&mut query, &col(i, "product_id"), &col(p, "id")),
            Some(p),
            "the one dropped on joins the one dragged"
        );
        query.joins[0].kind = JoinKind::Left;
        assert_eq!(loose(&query), HashSet::from([i, p]));
        let (from, kinds) = if through_first {
            (
                col(i, "order_id"),
                [(i, JoinKind::Inner), (p, JoinKind::Left)],
            )
        } else {
            (col(p, "id"), [(p, JoinKind::Inner), (i, JoinKind::Right)])
        };
        assert_eq!(connect(&mut query, &from, &col(o, "id")), Some(from.source));
        let found: HashMap<SourceId, JoinKind> = query
            .joins
            .iter()
            .map(|join| (join.source, join.kind))
            .collect();
        assert_eq!(found, HashMap::from(kinds));
        assert!(loose(&query).is_empty());
        let expected = if through_first {
            "select o.id\nfrom orders o\njoin order_items oi on oi.order_id = o.id\n\
             left join products p on p.id = oi.product_id;"
        } else {
            "select o.id\nfrom orders o\njoin products p on p.id = o.id\n\
             right join order_items oi on p.id = oi.product_id;"
        };
        assert_eq!(text(&query), expected);
    }
}

/// A condition that closes a ring goes to the join written later.
#[test]
fn a_ring_of_boxes_still_makes_a_statement() {
    let (mut query, o) = canvas();
    let c = add_table(&mut query, customers(), &target());
    let i = add_table(&mut query, order_items(), &target());
    connect(&mut query, &col(c, "id"), &col(o, "customer_id"));
    connect(&mut query, &col(i, "order_id"), &col(o, "id"));
    assert_eq!(
        connect(&mut query, &col(i, "id"), &col(c, "referrer_id")),
        Some(c),
    );
    assert!(loose(&query).is_empty());
    assert_eq!(hanging_from(&query, i), HashSet::from([c]));
    assert_eq!(hanging_from(&query, o), HashSet::from([i, c]));
    assert_eq!(hanging_from(&query, c), HashSet::new());
    // The other way round is the same join, not a second one waiting for the first.
    assert_eq!(
        connect(&mut query, &col(c, "country"), &col(i, "product_id")),
        Some(c),
    );
    assert!(loose(&query).is_empty());
    text(&query);
}

/// Whatever columns are joined in whatever order, a box is not joined exactly when no chain of
/// them reaches the base.
#[test]
fn any_order_of_joins_reaches_every_box_it_can() {
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = |below: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::from(below)) as u32
    };
    const BOXES: u32 = 6;
    for _ in 0..400 {
        let (mut query, _) = canvas();
        for _ in 1..BOXES {
            add_table(&mut query, customers(), &target());
        }
        let mut reach: Vec<u32> = (0..=BOXES).collect();
        for _ in 0..next(9) {
            let (a, b) = (1 + next(BOXES), 1 + next(BOXES));
            let done = connect(
                &mut query,
                &col(SourceId(a), "id"),
                &col(SourceId(b), ["id", "total", "country"][next(3) as usize]),
            );
            assert_eq!(done.is_some(), a != b);
            let (from, to) = (reach[a as usize], reach[b as usize]);
            for group in &mut reach {
                if *group == from {
                    *group = to;
                }
            }
            let joined: Vec<SourceId> = query.joins.iter().map(|join| join.source).collect();
            let once: HashSet<SourceId> = joined.iter().copied().collect();
            assert_eq!(once.len(), joined.len(), "one join a box: {joined:?}");
            assert!(!once.contains(&SourceId(1)), "the base has no join");
        }
        let expected: HashSet<SourceId> = (2..=BOXES)
            .filter(|id| reach[*id as usize] != reach[1])
            .map(SourceId)
            .collect();
        assert_eq!(loose(&query), expected, "{query:#?}");
    }
}

#[test]
fn a_box_goes_with_all_that_uses_it() {
    let (mut query, o) = canvas();
    let c = add_table(&mut query, customers(), &target());
    let i = add_table(&mut query, order_items(), &target());
    let p = add_table(&mut query, table("products", &["id", "price"]), &target());
    connect(&mut query, &col(c, "id"), &col(o, "customer_id"));
    connect(&mut query, &col(i, "order_id"), &col(o, "id"));
    connect(&mut query, &col(p, "id"), &col(i, "product_id"));
    connect(&mut query, &col(c, "country"), &col(i, "id"));
    let on_items = |column: &str| Test::Compare {
        op: Op::Gt,
        right: Operand::Column(col(i, column)),
    };
    let test = |source: SourceId, column: &str, test: Test| Condition::Test {
        column: col(source, column),
        test,
    };
    let positive = Test::Compare {
        op: Op::Gt,
        right: Operand::Value("0".to_owned()),
    };
    query.fields = vec![
        Field {
            filter: Some(on_items("id")),
            ..Field::of_column(col(o, "total"))
        },
        Field::of_column(col(i, "product_id")),
        Field {
            group: Grouping::CountIf(on_items("id")),
            ..Field::of_column(col(p, "price"))
        },
    ];
    let mut paid = Query::of_table(SourceId(9), "pa", table("payments", &["order_id"]));
    paid.filter = Group::all(vec![
        test(
            SourceId(9),
            "order_id",
            Test::Between {
                low: Operand::Column(col(o, "id")),
                high: Operand::Column(col(i, "order_id")),
            },
        ),
        test(SourceId(9), "order_id", positive.clone()),
    ]);
    query.filter = Group::all(vec![
        test(o, "total", positive.clone()),
        Condition::Group(Group::any(vec![
            test(i, "id", positive.clone()),
            test(o, "total", on_items("id")),
        ])),
        Condition::Group(Group::any(vec![
            test(i, "id", positive.clone()),
            test(o, "total", positive.clone()),
        ])),
        Condition::Custom("oi.id > 3".to_owned()),
        Condition::Exists {
            negated: false,
            query: Box::new(paid),
        },
    ]);

    assert!(remove_source(&mut query, i));
    assert!(query.source(i).is_none());
    let joins: Vec<(SourceId, usize)> = query
        .joins
        .iter()
        .map(|join| (join.source, join.on.items.len()))
        .collect();
    assert_eq!(joins, [(c, 1)], "products had no other condition");
    assert_eq!(loose(&query), HashSet::from([p]));
    assert_eq!(query.fields.len(), 2);
    assert_eq!(query.fields[0].filter, None);
    assert_eq!(query.fields[1].group, Grouping::None);
    let [
        first,
        group,
        Condition::Custom(_),
        Condition::Exists { query: paid, .. },
    ] = &query.filter.items[..]
    else {
        panic!("{:?}", query.filter);
    };
    assert_eq!(*first, test(o, "total", positive.clone()));
    assert_eq!(
        *group,
        Condition::Group(Group::any(vec![test(o, "total", positive)]))
    );
    assert_eq!(paid.filter.items.len(), 1);

    let before = query.clone();
    assert!(!remove_source(&mut query, i), "gone already");
    assert!(!remove_source(&mut query, o), "the base table");
    assert_eq!(query, before);
}

#[test]
fn a_box_removed_gives_its_number_and_alias_back() {
    let (mut query, _) = canvas();
    let c = add_table(&mut query, customers(), &target());
    remove_source(&mut query, c);
    let again = add_table(&mut query, customers(), &target());
    assert_eq!(
        (again, query.source(again).unwrap().alias.as_str()),
        (c, "c")
    );
}

#[test]
fn a_tick_shows_the_column_and_takes_back_only_what_it_gave() {
    let (mut query, o) = canvas();
    let total = col(o, "total");
    assert!(!is_ticked(&query, &total));
    tick(&mut query, &total, true);
    tick(&mut query, &total, true);
    assert!(is_ticked(&query, &total));
    assert_eq!(query.fields.len(), 2, "one row, however often");
    assert_eq!(query.fields[1], Field::of_column(total.clone()));

    tick(&mut query, &total, false);
    assert_eq!(query.fields.len(), 1);

    // A row that also sorts or filters only hides, and shows again.
    tick(&mut query, &total, true);
    query.fields[1].sort = Some(Sort {
        descending: true,
        rank: 1,
    });
    query.fields[1].name = "amount".to_owned();
    tick(&mut query, &total, false);
    assert_eq!(query.fields.len(), 2);
    assert!(!query.fields[1].show && !is_ticked(&query, &total));
    tick(&mut query, &total, true);
    assert!(is_ticked(&query, &total));
    assert_eq!(query.fields[1].name, "amount");
}

#[test]
fn a_join_kept_from_a_file_with_no_condition_does_not_stop_a_new_one() {
    let (mut query, o) = canvas();
    let c = add_table(&mut query, customers(), &target());
    query.joins.push(Join {
        source: c,
        kind: JoinKind::Left,
        on: Group::default(),
    });
    assert_eq!(
        connect(&mut query, &col(c, "id"), &col(o, "customer_id")),
        Some(c)
    );
    assert_eq!(query.joins.len(), 1, "{:?}", query.joins);
    assert!(loose(&query).is_empty());
}

fn ranks(query: &Query) -> Vec<Option<(u32, bool)>> {
    query
        .fields
        .iter()
        .map(|field| field.sort.map(|sort| (sort.rank, sort.descending)))
        .collect()
}

#[test]
fn sorts_are_ranked_in_the_order_they_were_picked() {
    let (mut query, o) = canvas();
    for column in ["customer_id", "total"] {
        tick(&mut query, &col(o, column), true);
    }
    set_sort(&mut query, 2, Some(true));
    set_sort(&mut query, 0, Some(false));
    set_sort(&mut query, 1, Some(false));
    assert_eq!(
        ranks(&query),
        [Some((2, false)), Some((3, false)), Some((1, true))]
    );
    assert!(
        text(&query).contains("order by o.total desc, o.id, o.customer_id;"),
        "{}",
        text(&query)
    );

    // Another direction keeps the place; a row that stops lets the later ones move up.
    set_sort(&mut query, 0, Some(true));
    assert_eq!(query.fields[0].sort.unwrap().rank, 2);
    set_sort(&mut query, 2, None);
    assert_eq!(ranks(&query), [Some((1, true)), Some((2, false)), None]);

    // Again, it comes last.
    set_sort(&mut query, 2, Some(false));
    assert_eq!(query.fields[2].sort.unwrap().rank, 3);

    set_sort(&mut query, 9, Some(true));
    assert_eq!(query.fields.len(), 3, "no such row: nothing");
}

#[test]
fn a_row_or_a_box_removed_closes_the_ranks() {
    let (mut query, o) = canvas();
    let c = add_table(&mut query, customers(), &target());
    connect(&mut query, &col(c, "id"), &col(o, "customer_id"));
    tick(&mut query, &col(c, "name"), true);
    tick(&mut query, &col(o, "total"), true);
    set_sort(&mut query, 1, Some(false));
    set_sort(&mut query, 2, Some(true));
    set_sort(&mut query, 0, Some(false));

    remove_source(&mut query, c);
    assert_eq!(ranks(&query), [Some((2, false)), Some((1, true))]);

    remove_field(&mut query, 1);
    assert_eq!(ranks(&query), [Some((1, false))]);
    remove_field(&mut query, 5);
    assert_eq!(query.fields.len(), 1);
}
