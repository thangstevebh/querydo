//! The `SELECT` of table data: how it is written, which WHERE and ORDER BY text it takes, and the
//! text a click on a column head or Filter… writes.

use qd_core::{DbKind, FilterField, FilterProblem, FilterProblemKind};
use qd_sql::{
    CellValue, Comparison, ReadCheck, TableQuery, TableSelect, TextOp, ValueOp, add_condition,
    add_order, classify, condition, order_text, select_shape, statement_count, table_select,
};

use DbKind::{MySql, Postgres, SqlServer, Sqlite};
use FilterField::{OrderBy, Where};
use FilterProblemKind::{
    Clause, EndsStatement, ExecutableComment, NotARead, NotClosed, ParenthesisNotClosed,
    ParenthesisNotOpened,
};

const KINDS: [DbKind; 4] = DbKind::ALL;

fn query(filter: &str, order: &str) -> TableQuery {
    TableQuery {
        namespace: Some("public".into()),
        relation: "orders".into(),
        filter: filter.into(),
        order: order.into(),
    }
}

fn select(filter: &str, order: &str, kind: DbKind) -> Result<TableSelect, FilterProblem> {
    table_select(&query(filter, order), kind)
}

fn sql(filter: &str, order: &str, kind: DbKind) -> String {
    select(filter, order, kind)
        .unwrap_or_else(|problem| panic!("{kind:?} {filter:?} {order:?}: {problem:?}"))
        .sql
}

/// The problem with `text`, and the part of it the problem points at, in each field it has one in.
#[track_caller]
fn refused(text: &str, kind: DbKind, problem: FilterProblemKind, at: &str) {
    for field in [Where, OrderBy] {
        let query = match field {
            Where => query(text, ""),
            OrderBy => query("", text),
        };
        let found = table_select(&query, kind).expect_err(text);
        assert_eq!(found.field, field, "{kind:?} {text:?}");
        assert_eq!(found.kind, problem, "{kind:?} {field:?} {text:?}");
        assert_eq!(&text[found.at], at, "{kind:?} {field:?} {text:?}");
    }
}

#[track_caller]
fn taken(text: &str, kind: DbKind) {
    let built = sql(text, "", kind);
    assert!(built.contains(text.trim()), "{built}");
    sql("", text, kind);
}

#[test]
fn the_statement_by_dialect() {
    for (kind, table) in [
        (Postgres, r#""public"."orders""#),
        (Sqlite, r#""public"."orders""#),
        (MySql, "`public`.`orders`"),
        (SqlServer, "[public].[orders]"),
    ] {
        let from = format!("select * from {table}");
        assert_eq!(sql("", "", kind), from);
        assert_eq!(sql(" \t\n ", "  ", kind), from, "blank fields");
        assert_eq!(sql("a = 1", "", kind), format!("{from} where (a = 1)"));
        assert_eq!(sql("", "a desc", kind), format!("{from} order by a desc"));
        assert_eq!(
            sql("  a = 1 or b = 2 ", " a, b desc ", kind),
            format!("{from} where (a = 1 or b = 2) order by a, b desc")
        );
    }
}

#[test]
fn names_are_always_quoted() {
    let named = |namespace: Option<&str>, relation: &str, kind| {
        let query = TableQuery {
            namespace: namespace.map(str::to_owned),
            relation: relation.into(),
            ..TableQuery::default()
        };
        table_select(&query, kind).unwrap().sql
    };
    assert_eq!(named(None, "t", Postgres), r#"select * from "t""#);
    assert_eq!(
        named(Some("a\"b"), "order; drop table x", Postgres),
        r#"select * from "a""b"."order; drop table x""#
    );
    assert_eq!(named(Some("db"), "a`b", MySql), "select * from `db`.`a``b`");
    assert_eq!(
        named(Some("dbo"), "a]b", SqlServer),
        "select * from [dbo].[a]]b]"
    );
}

/// Cells of the result are edited as those of `select *`.
#[test]
fn the_result_is_one_table() {
    for kind in KINDS {
        let shape = select_shape(&sql("a = 1", "b", kind), kind);
        assert!(shape.select && !shape.set_operation && !shape.derived_tables && !shape.ctes);
        assert_eq!(shape.relations.len(), 1, "{kind:?}");
        let shape = select_shape(
            &sql("id in (select id from b union select id from c)", "", kind),
            kind,
        );
        assert!(!shape.set_operation && shape.nested_set_operation);
    }
}

#[test]
fn a_comment_at_the_end_does_not_swallow_what_follows() {
    for kind in KINDS {
        let built = sql("a = 1 -- only these", "b", kind);
        assert!(built.ends_with("where (a = 1 -- only these\n) order by b"));
        assert!(sql("a = 1 --", "", kind).ends_with("(a = 1 --\n)"));
        assert!(sql("a = 1 /* x */", "", kind).ends_with("(a = 1 /* x */)"));
        assert!(sql("a = 1 -- x\nand b = 2", "", kind).ends_with("-- x\nand b = 2)"));
        assert!(sql("", "a -- x", kind).ends_with("order by a -- x"));
        assert_eq!(sql("-- a = 1", "/* b */", kind), sql("", "", kind));
        assert!(sql("'--' = a", "", kind).ends_with("('--' = a)"));
    }
    assert!(sql("a = 1 # x", "", MySql).ends_with("(a = 1 # x\n)"));
    // `#` is an operator here, and a comment is not closed by it.
    assert!(sql("a # 1 = 2", "", Postgres).ends_with("(a # 1 = 2)"));
    // Without the space MySQL reads two minus signs.
    assert!(sql("a = 5--1", "", MySql).ends_with("(a = 5--1)"));
}

#[test]
fn what_ends_the_statement() {
    for kind in KINDS {
        refused(
            "status = 'paid'; delete from orders",
            kind,
            EndsStatement,
            ";",
        );
        refused("a;", kind, EndsStatement, ";");
        refused("(a; b)", kind, EndsStatement, ";");
        taken("a = ';'", kind);
        taken("a = 1 /* ; */", kind);
        taken("a = 1 -- ;", kind);
    }
    let problem = select("status = 'paid'; delete from orders", "", Postgres).unwrap_err();
    assert_eq!(problem.at, 15..16, "character 16 of the field");

    refused(
        "a = 1\ngo\ndelete from orders",
        SqlServer,
        EndsStatement,
        "go",
    );
    refused("a = 1\nGO 5", SqlServer, EndsStatement, "GO 5");
    taken("go = 1", SqlServer);
    taken("a = 1\n and go = 1", SqlServer);
    taken("a = 1\ngo", Postgres);

    refused("a = 1;\ndelimiter $$", MySql, EndsStatement, ";");
    for text in ["delimiter = ','", "a = 1 or\ndelimiter = ','"] {
        taken(text, MySql);
    }
}

#[test]
fn comments_the_server_runs() {
    for text in ["a = 1 /*! or 1 = 1 */", "a = 1 /*M!100100 or 1 = 1 */"] {
        let comment = &text[6..];
        refused(text, MySql, ExecutableComment, comment);
        for kind in [Postgres, Sqlite, SqlServer] {
            taken(text, kind);
        }
    }
    refused(
        "a /*!80000 into outfile '/tmp/x' */",
        MySql,
        ExecutableComment,
        "/*!80000 into outfile '/tmp/x' */",
    );
    refused("a = 1 /*! or (", MySql, ExecutableComment, "/*! or (");
    taken("a = 1 /*+ hint */", MySql);
}

#[test]
fn what_is_not_closed() {
    for kind in KINDS {
        refused("a = 'paid", kind, NotClosed, "'paid");
        refused("a = 'it''s", kind, NotClosed, "'it''s");
        refused("a = 1 /* why", kind, NotClosed, "/* why");
        refused("a = (b = 'x)", kind, NotClosed, "'x)");
        refused("'", kind, NotClosed, "'");
    }
    refused("\"a = 1", Postgres, NotClosed, "\"a = 1");
    refused("\"a = 1", MySql, NotClosed, "\"a = 1");
    refused("`a = 1", MySql, NotClosed, "`a = 1");
    refused("[a = 1", SqlServer, NotClosed, "[a = 1");
    refused("[a]] = 1", SqlServer, NotClosed, "[a]] = 1");
    refused("[a = 1", Sqlite, NotClosed, "[a = 1");
    refused("a = $$x", Postgres, NotClosed, "$$x");
    refused("a = $q$x$$", Postgres, NotClosed, "$q$x$$");
    refused(r"a = E'x\'", Postgres, NotClosed, r"E'x\'");
    refused(r"a = 'x\'", MySql, NotClosed, r"'x\'");
    refused("/* /* */", Postgres, NotClosed, "/* /* */");
    taken(r"a = 'x\'", Postgres);
    taken("a = $$x$$", Postgres);
    taken("a = any (array[1, 2])", Postgres);
}

#[test]
fn parentheses_stay_inside() {
    for kind in KINDS {
        refused(
            "status in ('paid', 'shipped'",
            kind,
            ParenthesisNotClosed,
            "(",
        );
        refused("((a)", kind, ParenthesisNotClosed, "(");
        refused("a)", kind, ParenthesisNotOpened, ")");
        refused(") or (a", kind, ParenthesisNotOpened, ")");
        refused("(a)) or ((b)", kind, ParenthesisNotOpened, ")");
        refused("a -- (\n)", kind, ParenthesisNotOpened, ")");
        taken("(a)", kind);
        taken("a = ')' and b = '('", kind);
        taken("a = 1 /* ) */", kind);
    }
    let problem = select("status in ('paid', 'shipped'", "", Postgres).unwrap_err();
    assert_eq!(problem.at, 10..11, "character 11 of the field");
    let problem = select("(a) or ((b)", "", Postgres).unwrap_err();
    assert_eq!(problem.at, 7..8, "the one that stays open");
    refused(
        "1 = 1) into outfile '/tmp/x' -- ",
        MySql,
        ParenthesisNotOpened,
        ")",
    );
}

#[test]
fn clauses_of_another_kind() {
    for word in [
        "group",
        "having",
        "window",
        "qualify",
        "order",
        "limit",
        "offset",
        "fetch",
        "for",
        "into",
        "union",
        "intersect",
        "except",
        "minus",
        "returning",
        "procedure",
        "lock",
        "option",
    ] {
        for kind in KINDS {
            let upper = word.to_uppercase();
            refused(&format!("a {word} b"), kind, Clause(upper.clone()), word);
            refused(&format!("a\n{upper}"), kind, Clause(upper.clone()), &upper);
            taken(&format!("a = '{word}'"), kind);
            taken(&format!("a = 1 -- {word}"), kind);
            // `FETCH` starts a statement of T-SQL; `INTO` there and on PostgreSQL makes a table.
            if !matches!(
                (word, kind),
                ("fetch" | "into", SqlServer) | ("into", Postgres)
            ) {
                taken(&format!("a in (select b from c {word} d)"), kind);
                taken(&format!("orders.{word} = 1"), kind);
            }
        }
    }
    refused("id for update", Postgres, Clause("FOR".into()), "for");
    refused(
        "total desc limit 10",
        Postgres,
        Clause("LIMIT".into()),
        "limit",
    );
    // A number does not hide the word after it.
    for kind in KINDS {
        for number in ["1.", "1.5", "1e5"] {
            refused(
                &format!("{number}for update"),
                kind,
                Clause("FOR".into()),
                "for",
            );
        }
    }
    for kind in [Postgres, Sqlite, SqlServer] {
        refused("1for update", kind, Clause("FOR".into()), "for");
    }
    refused("1 .for update", MySql, Clause("FOR".into()), "for");
    // Quoted, it is a name.
    taken("\"offset\" > 1", Postgres);
    taken("`lock` = 1", MySql);
    taken("[option] = 1", SqlServer);
    // After a word that is not a table's name.
    refused("a. b limit 1", Postgres, Clause("LIMIT".into()), "limit");
}

#[test]
fn text_people_type() {
    for kind in KINDS {
        for text in [
            "status = 'paid' and total > 100",
            "a = 1 or b = 2",
            "not a",
            "a between 1 and 2",
            "case when a = 1 then b else c end = 2",
            "a in (select b from c where d = 1 order by e)",
            "exists (select 1 from b where b.id = orders.id union all select 2)",
            "a is null",
            "lower(a) like '%x%' escape '!'",
            "a = 'Říz káva 🧾' and b = 1",
        ] {
            let built = sql(text, "", kind);
            assert_eq!(statement_count(&built, kind), 1, "{built}");
            assert_eq!(classify(&built, kind).read, ReadCheck::Reads, "{built}");
        }
        for order in [
            "id",
            "id desc, total",
            "lower(a), 2 desc",
            "case when a = 1 then 0 else 1 end, id",
            "(select max(b) from c where c.id = orders.id group by d)",
            "row_number() over (partition by a order by b)",
        ] {
            sql("", order, kind);
        }
    }
    for text in [
        "a is distinct from b",
        "extract(year from placed_at) = 2026",
        "substring(a from 1 for 2) = 'x'",
        "placed_at >= now() - interval '7 days'",
        "tags @> array['x'] and data ->> 'k' = 'v'",
        "a = any ('{1,2}') and b::text ~* '^x'",
        "name collate \"C\" > 'a'",
    ] {
        sql(text, "a nulls last, b using >", Postgres);
    }
    for text in [
        "placed_at > now() - interval 7 day",
        "match (a) against ('x' in boolean mode)",
        "a <=> null and b regexp '^x' or @x := 1",
        "a = \"paid\"",
    ] {
        sql(text, "field(status, 'a', 'b'), id desc", MySql);
    }
    sql("a glob '*x' and rowid > 5", "a collate nocase", Sqlite);
    sql(
        "placed_at > dateadd(day, -7, getdate()) and a like N'x[0-9]%'",
        "a collate Latin1_General_CI_AS desc, iif(b = 1, 0, 1)",
        SqlServer,
    );
}

/// T-SQL needs no `;` between statements, and SQL Server has no read-only session.
#[test]
fn another_statement() {
    let problem = |order: &str, kind| select("", order, kind).unwrap_err();
    for order in [
        "id delete from orders",
        "id update orders set a = 1",
        "id drop table orders",
        "id exec sp_who",
        "id select 1",
        "1delete from orders",
        "1edelete from orders",
        "€delete from orders",
        "'a'delete from orders",
        "[id]truncate table orders",
    ] {
        let found = problem(&format!(" {order} "), SqlServer);
        assert_eq!((found.field, &found.kind), (OrderBy, &NotARead), "{order}");
        assert_eq!(found.at, 1..1 + order.len(), "{order}");
    }
    // The first field with a problem, and the second when the first has none.
    let both = select("a = 1", "id delete from orders", SqlServer).unwrap_err();
    assert_eq!(both.field, OrderBy);
    let both = select("a;", "b;", SqlServer).unwrap_err();
    assert_eq!(both.field, Where);

    let writes = select("exists (select 1 into x)", "", Postgres).unwrap_err();
    assert_eq!((writes.field, writes.kind), (Where, NotARead));
    let off = "set_config('transaction_read_only', 'off', true) = 'off'";
    let off = select(off, "", Postgres).unwrap_err();
    assert_eq!((off.field, off.kind), (Where, NotARead));
}

/// Whatever the text, it never panics, and what it takes reads: one statement, one table.
#[test]
fn no_text_gets_out() {
    let pieces = [
        "a",
        " = ",
        "1",
        "'x'",
        "'",
        "\"",
        "`",
        "[",
        "]",
        "(",
        ")",
        ";",
        "--",
        "#",
        "/*",
        "*/",
        "/*!",
        "\n",
        "go",
        "$$",
        "\\",
        "for",
        "update",
        "delete from t",
        "into",
        "é",
        ".",
        "E'",
        "N'",
        "delimiter x",
    ];
    let mut seed = 7u64;
    let mut next = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize
    };
    let mut accepted = 0;
    for _ in 0..5_000 {
        let length = next() % 7;
        let text: String = (0..length).map(|_| pieces[next() % pieces.len()]).collect();
        for kind in KINDS {
            for (filter, order) in [(text.as_str(), "id"), ("id = 1", text.as_str())] {
                match select(filter, order, kind) {
                    Ok(built) => {
                        accepted += 1;
                        assert_eq!(statement_count(&built.sql, kind), 1, "{kind:?} {text:?}");
                        assert_eq!(classify(&built.sql, kind).read, ReadCheck::Reads);
                        if order == "id" {
                            assert!(built.sql.ends_with(" order by id"), "{}", built.sql);
                        }
                    }
                    Err(problem) => {
                        let field = if problem.field == Where {
                            filter
                        } else {
                            order
                        };
                        assert!(field.get(problem.at.clone()).is_some(), "{problem:?}");
                        assert!(!problem.at.is_empty(), "{kind:?} {text:?} {problem:?}");
                    }
                }
            }
            let _ = add_condition(&text, "x = 1", kind);
            let _ = add_order(&text, "x", kind);
        }
    }
    assert!(accepted > 500, "{accepted}");
}

#[test]
fn a_position_in_the_statement_is_one_in_a_field() {
    let filter = "  říz = 'ô' and total >> 100";
    let built = select(filter, " totl desc", Postgres).unwrap();
    let position = |text: &str| {
        let byte = built.sql.find(text).unwrap();
        built.sql[..byte].chars().count() as u32 + 1
    };
    assert_eq!(
        built.field_at(position(">>")),
        Some((Where, filter.find(">>").unwrap()))
    );
    assert_eq!(built.field_at(position("říz")), Some((Where, 2)));
    assert_eq!(built.field_at(position("totl")), Some((OrderBy, 1)));
    assert_eq!(built.field_at(position("desc")), Some((OrderBy, 6)));
    assert_eq!(
        built.field_at(position(") order")),
        Some((Where, filter.len()))
    );
    let end = built.sql.chars().count() as u32 + 1;
    assert_eq!(built.field_at(end), Some((OrderBy, 10)), "at end of input");
    assert_eq!(built.field_at(u32::MAX), Some((OrderBy, 10)));
    for outside in [0, 1, position("\"orders\"")] {
        assert_eq!(built.field_at(outside), None, "{outside}");
    }
    let plain = select("", "", Postgres).unwrap();
    assert_eq!(plain.field_at(20), None);
    let commented = select("a = -- x", "", Postgres).unwrap();
    let close = commented.sql.chars().count() as u32;
    assert_eq!(commented.field_at(close), Some((Where, 8)));
}

#[test]
fn the_order_of_a_column() {
    assert_eq!(order_text("total", false, Postgres), "total");
    assert_eq!(order_text("placed_at", true, Postgres), "placed_at desc");
    assert_eq!(order_text("Total", true, Postgres), r#""Total" desc"#);
    assert_eq!(order_text("order", false, MySql), "`order`");
    assert_eq!(order_text("a b", true, SqlServer), "[a b] desc");
    assert_eq!(order_text("offset", false, Postgres), r#""offset""#);
    assert_eq!(order_text("Lock", false, Sqlite), r#""Lock""#);
    for kind in KINDS {
        // Names a field refuses bare are written so that it takes them.
        for name in [
            "limit", "offset", "window", "group", "lock", "option", "for", "go", "x;y",
        ] {
            let order = order_text(name, true, kind);
            assert!(select("", &order, kind).is_ok(), "{kind:?} {order}");
        }
        assert_eq!(add_order("", "a", kind), "a");
        assert_eq!(add_order("  ", "a desc", kind), "a desc");
        assert_eq!(add_order("a", "b desc", kind), "a, b desc");
        assert_eq!(add_order(" a desc, ", "b", kind), "a desc, b");
        assert_eq!(add_order("f(a, b)  ", "c", kind), "f(a, b), c");
        assert_eq!(add_order("a -- newest", "b", kind), "a, b -- newest");
        assert_eq!(add_order("-- newest", "b", kind), "b -- newest");
        assert_eq!(add_order("'--'", "b", kind), "'--', b");
    }
}

#[test]
fn one_more_condition() {
    let c = "\"total\" > 100";
    for kind in KINDS {
        let add = |filter: &str| add_condition(filter, c, kind);
        assert_eq!(add(""), c);
        assert_eq!(add(" \n"), c);
        assert_eq!(add("a = 1"), format!("a = 1 and {c}"));
        assert_eq!(add(" a = 1 and b = 2 "), format!("a = 1 and b = 2 and {c}"));
        assert_eq!(add("a = 1 or b = 2"), format!("(a = 1 or b = 2) and {c}"));
        assert_eq!(add("a = 1 OR b = 2"), format!("(a = 1 OR b = 2) and {c}"));
        assert_eq!(add("(a = 1 or b = 2)"), format!("(a = 1 or b = 2) and {c}"));
        assert_eq!(add("a = 'x or y'"), format!("a = 'x or y' and {c}"));
        assert_eq!(add("a = 1 -- or b"), format!("a = 1 and {c} -- or b"));
        assert_eq!(
            add("a = 1 or b = 2 -- why"),
            format!("(a = 1 or b = 2) and {c} -- why")
        );
        assert_eq!(add("-- a = 1"), format!("{c} -- a = 1"));
        assert_eq!(
            add("a between 1 and 2"),
            format!("a between 1 and 2 and {c}")
        );
        for filter in [
            "a = 1",
            "a = 1 or b = 2 -- why",
            "-- a = 1",
            "a /* x */ = 1 /* y */",
        ] {
            assert!(select(&add(filter), "", kind).is_ok(), "{filter}");
        }
    }
    assert_eq!(add_condition("a || b", "c", MySql), "(a || b) and c");
    assert_eq!(add_condition("a xor b", "c", MySql), "(a xor b) and c");
    assert_eq!(
        add_condition("a || b = 'x'", "c", Postgres),
        "a || b = 'x' and c"
    );
}

fn text(op: TextOp, text: &str, match_case: bool) -> Comparison {
    Comparison::Text {
        op,
        text: text.into(),
        match_case,
    }
}

fn number(op: ValueOp, text: &str) -> Comparison {
    Comparison::Value {
        op,
        value: CellValue::Number(text.into()),
    }
}

/// Every condition fits in a WHERE field, whatever the column and the value are.
#[test]
fn conditions_fit_their_field() {
    let values = [
        "",
        "paid",
        "it's",
        r"a\b",
        r"\",
        "%",
        "50% off!",
        "a_b",
        "[x]",
        "*?",
        "'; drop table t --",
        "(",
        ")",
        "/*",
        "/*!",
        "--",
        "#",
        "$$",
        "Říz 🧾",
        "a\nb",
        "\0",
        "go\n",
        "!",
    ];
    let names = [
        "status", "a b", "order", "x\"y", "x`y", "x]y", "a;b", "--", "(", "Říz",
    ];
    let ops = [
        TextOp::Equals,
        TextOp::NotEquals,
        TextOp::Contains,
        TextOp::NotContains,
        TextOp::StartsWith,
        TextOp::EndsWith,
    ];
    for kind in KINDS {
        for name in names {
            for value in values {
                for type_name in ["text", "jsonb", "uuid"] {
                    for op in ops {
                        for match_case in [false, true] {
                            let made =
                                condition(name, type_name, &text(op, value, match_case), kind);
                            if let Err(problem) = select(&made, "", kind) {
                                panic!("{kind:?} {made}: {problem:?}");
                            }
                        }
                    }
                }
                let made = condition(name, "int", &number(ValueOp::Greater, value), kind);
                assert!(select(&made, "", kind).is_ok(), "{kind:?} {made}");
            }
        }
    }
}

#[test]
fn conditions_by_dialect() {
    use CellValue::{Number, Text};
    use TextOp::{Contains, EndsWith, Equals, NotContains, NotEquals, StartsWith};
    let mut out = String::new();
    let cases: Vec<(&str, Comparison)> = vec![
        ("text", Comparison::Null),
        ("text", Comparison::NotNull),
        ("bool", Comparison::True),
        ("bool", Comparison::False),
        ("text", Comparison::Empty),
        ("jsonb", Comparison::NotEmpty),
        ("varchar", text(Equals, "Paid", false)),
        ("varchar", text(Equals, "Paid", true)),
        ("varchar", text(NotEquals, "it's", false)),
        ("varchar", text(Contains, "mai", false)),
        ("varchar", text(Contains, "mai", true)),
        ("varchar", text(NotContains, "50%", false)),
        ("varchar", text(NotContains, "a*b", true)),
        ("varchar", text(StartsWith, "a_b!", false)),
        ("varchar", text(EndsWith, r"c:\x", false)),
        ("varchar", text(EndsWith, "[x]", true)),
        ("json", text(Contains, "k", false)),
        (
            "uuid",
            text(Equals, "0e984725-c51c-4bf4-9960-e1c80e27aba0", false),
        ),
        ("numeric", number(ValueOp::Greater, "100")),
        ("numeric", number(ValueOp::NotEquals, "-1.5e3")),
        ("numeric", number(ValueOp::Equals, "NaN")),
        ("float4", number(ValueOp::Equals, "0.1")),
        ("float", number(ValueOp::Equals, "0.1")),
        ("float", number(ValueOp::NotEquals, "0.1")),
        ("float", number(ValueOp::AtLeast, "0.1")),
        ("real", number(ValueOp::AtMost, "0.1")),
        (
            "timestamptz",
            Comparison::Value {
                op: ValueOp::AtLeast,
                value: Text("2026-12-06 19:58:12 +07:00".into()),
            },
        ),
        (
            "datetime",
            Comparison::Value {
                op: ValueOp::Less,
                value: Text("2026-12-06 19:58:12".into()),
            },
        ),
        (
            "numeric",
            Comparison::Between {
                low: Number("100".into()),
                high: Number("200".into()),
            },
        ),
        (
            "date",
            Comparison::Between {
                low: Text("2026-12-01".into()),
                high: Text("2026-12-06".into()),
            },
        ),
    ];
    for kind in KINDS {
        out.push_str(&format!("{kind:?}\n"));
        for (type_name, comparison) in &cases {
            let made = condition("total", type_name, comparison, kind);
            out.push_str(&format!("  {type_name}: {made}\n"));
        }
    }
    insta::assert_snapshot!(out);
}
