//! Metadata on SQL Server beyond the shared suite: DDL and details as snapshots, DDL that runs
//! again, what is turned off or not trusted, literals, and the 1,000-table timings (`--ignored`).

mod common;

use common::{RELATIONS, Server, SqlServerTarget, ddl, ddl_round_trip, drop_schema, exec, run};
use qd_core::{DbKind, KeyKind, TriggerEvent, TriggerTiming, Value};
use qd_driver::conformance::meta::{MetaTarget, prepare};
use qd_driver::conformance::{Target, scale, wide};

fn slug(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn ddl_and_details_match_snapshots() {
    let target = SqlServerTarget::new(Server::SqlServer2022);
    prepare(&target).await;
    let introspector = target.driver().introspector();
    let mut session = Server::SqlServer2022.connect().await;
    let ns = target.namespace();
    for name in RELATIONS {
        let text = ddl(introspector.as_ref(), session.as_mut(), &ns, name).await;
        insta::assert_snapshot!(format!("ddl_{}", slug(name)), text, name);
    }
    for name in ["child", "events"] {
        let details = introspector
            .details(session.as_mut(), &ns, name)
            .await
            .unwrap()
            .unwrap();
        insta::assert_snapshot!(
            format!("details_{name}"),
            hide_made_up_names(&format!("{details:#?}"))
        );
    }
    session.close().await.unwrap();
}

/// The server ends a name it makes up (`FK__events__parent_i__55F4C372`) with a new number each
/// time the fixture is built.
fn hide_made_up_names(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("__") {
        let tail = &rest[at + 2..];
        let number = tail
            .get(..8)
            .filter(|n| n.chars().all(|c| c.is_ascii_hexdigit()));
        out.push_str(&rest[..at + 2]);
        match number {
            Some(_) if tail[8..].starts_with('"') => {
                out.push_str("<number>");
                rest = &tail[8..];
            }
            _ => rest = tail,
        }
    }
    out.push_str(rest);
    out
}

/// The DDL of each relation, run in a fresh database under the same schema, builds relations
/// whose DDL reads the same.
#[tokio::test(flavor = "multi_thread")]
async fn ddl_recreates_each_relation() {
    ddl_round_trip(Server::SqlServer2022).await;
}

/// A disabled index is not usable; a foreign key or a check turned off, or turned on again
/// `WITH NOCHECK`, is not trusted; a disabled trigger; an `INSTEAD OF` trigger on a view for two
/// events. In a schema of its own, dropped afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_off_or_not_trusted() {
    let ns = "qd_meta_parts";
    let mut session = Server::SqlServer2022.connect().await;
    for sql in [
        drop_schema(ns),
        format!("create schema {ns}"),
        format!("create table {ns}.base (id int primary key, n int)"),
        format!(
            "create table {ns}.link (id int primary key, base_id int, \
             constraint link_off foreign key (base_id) references {ns}.base (id), \
             constraint link_unchecked foreign key (id) references {ns}.base (id), \
             constraint link_check_off check (id > 0), \
             constraint link_check_on check (id < 1000000), \
             constraint link_check_unchecked check (base_id > 0))"
        ),
        format!("alter table {ns}.link nocheck constraint link_off"),
        format!("alter table {ns}.link nocheck constraint link_unchecked"),
        format!("alter table {ns}.link with nocheck check constraint link_unchecked"),
        format!("alter table {ns}.link nocheck constraint link_check_off"),
        format!("alter table {ns}.link nocheck constraint link_check_unchecked"),
        format!("alter table {ns}.link with nocheck check constraint link_check_unchecked"),
        format!("create index base_n on {ns}.base (n)"),
        format!("alter index base_n on {ns}.base disable"),
        format!("create view {ns}.base_view as select id, n from {ns}.base"),
        format!(
            "create trigger {ns}.base_view_write on {ns}.base_view instead of delete, insert \
             as begin set nocount on; end"
        ),
        format!(
            "create trigger {ns}.base_off on {ns}.base after insert as begin set nocount on; end"
        ),
        format!("disable trigger {ns}.base_off on {ns}.base"),
    ] {
        exec(session.as_mut(), &sql).await;
    }
    let target = SqlServerTarget::new(Server::SqlServer2022);
    let introspector = target.driver().introspector();

    let link = introspector
        .details(session.as_mut(), ns, "link")
        .await
        .unwrap()
        .expect("link exists");
    let checks: Vec<(Option<&str>, Option<bool>, Option<bool>)> = link
        .keys
        .iter()
        .filter_map(|key| match &key.kind {
            KeyKind::Foreign {
                enforced,
                validated,
                ..
            }
            | KeyKind::Check {
                enforced,
                validated,
                ..
            } => Some((key.name.as_deref(), *enforced, *validated)),
            _ => None,
        })
        .collect();
    assert_eq!(
        checks,
        [
            (Some("link_off"), Some(false), Some(false)),
            (Some("link_unchecked"), Some(true), Some(false)),
            (Some("link_check_off"), Some(false), Some(false)),
            (Some("link_check_on"), Some(true), Some(true)),
            (Some("link_check_unchecked"), Some(true), Some(false)),
        ]
    );
    let base = introspector
        .details(session.as_mut(), ns, "base")
        .await
        .unwrap()
        .expect("base exists");
    let n = base.indexes.iter().find(|i| i.name == "base_n").unwrap();
    assert_eq!(
        (n.method.as_deref(), n.usable),
        (Some("NONCLUSTERED"), false)
    );

    let references = introspector
        .references(session.as_mut(), ns, "base")
        .await
        .unwrap()
        .expect("base exists");
    let names: Vec<(&str, Option<&str>)> = references
        .iter()
        .map(|r| (r.relation.as_str(), r.name.as_deref()))
        .collect();
    assert_eq!(
        names,
        [("link", Some("link_off")), ("link", Some("link_unchecked"))]
    );

    let triggers = introspector
        .triggers(session.as_mut(), ns, "base")
        .await
        .unwrap()
        .expect("base exists");
    let [off] = triggers.as_slice() else {
        panic!("{triggers:?}");
    };
    assert_eq!(
        (off.name.as_str(), off.timing, off.enabled, off.row_level),
        ("base_off", TriggerTiming::After, false, false)
    );
    let triggers = introspector
        .triggers(session.as_mut(), ns, "base_view")
        .await
        .unwrap()
        .expect("base_view exists");
    let [write] = triggers.as_slice() else {
        panic!("{triggers:?}");
    };
    assert_eq!(
        (write.timing, write.events.as_slice(), write.enabled),
        (
            TriggerTiming::InsteadOf,
            [TriggerEvent::Insert, TriggerEvent::Delete].as_slice(),
            true
        )
    );

    let view = introspector
        .properties(session.as_mut(), ns, "base_view")
        .await
        .unwrap()
        .expect("base_view exists");
    assert_eq!((view.total_bytes, view.estimated_rows), (None, None));
    assert!(view.created.is_some() && view.limits.is_empty(), "{view:?}");
    let empty = introspector
        .properties(session.as_mut(), ns, "base")
        .await
        .unwrap()
        .expect("base exists");
    assert_eq!(empty.estimated_rows, Some(0), "{empty:?}");
    exec(session.as_mut(), &drop_schema(ns)).await;
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn literals_reach_the_server_intact() {
    let mut session = Server::SqlServer2022.connect().await;
    for text in [
        "",
        "it's",
        r"a\b",
        r"ends with \",
        r"'; select 1; --",
        "two\nlines",
        "Říz káva 注文 🧾",
        "]]",
    ] {
        let sql = format!("select {}", qd_sql::quote_literal(text, DbKind::SqlServer));
        let rows = run(session.as_mut(), &sql).await.expect(&sql).1;
        assert_eq!(rows, [vec![Value::Text(text.to_owned())]], "{sql}");
    }
    session.close().await.unwrap();
}

/// `cargo test --release -p qd-driver-sqlserver --test introspect -- --ignored --nocapture`.
/// Builds `qd_meta_scale` the first time, then prints the timings.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "1,000-table timings"]
async fn scale_timings() {
    scale::measure(&SqlServerTarget::new(Server::SqlServer2022)).await;
}

/// `cargo test --release -p qd-driver-sqlserver --test introspect wide -- --ignored --nocapture`:
/// the four reads of the Properties tab on a 101-column table with 21 foreign keys, and the
/// references of a table 300 others point at.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "wide table timings"]
async fn wide_timings() {
    wide::measure(&SqlServerTarget::new(Server::SqlServer2022)).await;
}
