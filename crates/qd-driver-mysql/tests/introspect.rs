//! Metadata on MySQL and MariaDB beyond the shared suite: DDL and details as snapshots, DDL that
//! runs again, index kinds and virtual columns, checks not enforced, literals under both
//! backslash modes, and the 1,000-table timings (`--ignored`).

mod common;

use common::{MySqlTarget, RELATIONS, Server, connect_with, ddl, ddl_round_trip, exec, run};
use qd_core::{DbKind, KeyKind, MetadataLimit, Value};
use qd_driver::conformance::meta::{MetaTarget, prepare};
use qd_driver::conformance::{Target, scale, wide};

fn slug(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

async fn snapshots(server: Server) {
    let target = MySqlTarget::new(server);
    prepare(&target).await;
    let introspector = target.driver().introspector();
    let mut session = server.connect().await;
    let ns = target.namespace();
    for name in RELATIONS {
        let text = ddl(introspector.as_ref(), session.as_mut(), &ns, name).await;
        insta::assert_snapshot!(format!("ddl_{}_{}", server.name(), slug(name)), text, name);
    }
    let details = introspector
        .details(session.as_mut(), &ns, "child")
        .await
        .unwrap()
        .unwrap();
    insta::assert_debug_snapshot!(format!("details_{}_child", server.name()), details);
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn ddl_and_details_match_snapshots() {
    for server in Server::ALL {
        snapshots(server).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ddl_recreates_each_relation() {
    for server in Server::ALL {
        ddl_round_trip(server).await;
    }
}

/// An index the optimizer skips (MySQL `INVISIBLE`, MariaDB `IGNORED`) is not usable; `FULLTEXT`
/// is its own method; a virtual column is generated, not stored; the engine is a property. Built
/// by `root` in a database of its own, dropped afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn index_kinds_and_virtual_columns() {
    let ns = "qd_meta_parts";
    for server in Server::ALL {
        let (config, secret) = server.root_settings();
        let mut session = connect_with(&config, secret.as_ref()).await;
        let skipped = if server.is_mariadb() {
            "ignored"
        } else {
            "invisible"
        };
        for sql in [
            format!("drop database if exists {ns}"),
            format!("create database {ns}"),
            format!(
                "create table {ns}.notes (id integer primary key, body text, \
                 short varchar(10) as (left(body, 10)) virtual, \
                 fulltext index notes_body (body), index notes_short (short) {skipped}) \
                 engine = InnoDB"
            ),
        ] {
            exec(session.as_mut(), &sql).await;
        }
        let target = MySqlTarget::new(server);
        let introspector = target.driver().introspector();
        let details = introspector
            .details(session.as_mut(), ns, "notes")
            .await
            .unwrap()
            .expect("notes exists");
        let index = |name: &str| {
            details
                .indexes
                .iter()
                .find(|index| index.name == name)
                .unwrap_or_else(|| panic!("{name} in {:?}", details.indexes))
        };
        let body = index("notes_body");
        assert_eq!(
            (body.method.as_deref(), body.usable),
            (Some("FULLTEXT"), true),
            "{}",
            server.name()
        );
        assert!(!index("notes_short").usable, "{}", server.name());
        let short = details.columns.iter().find(|c| c.name == "short").unwrap();
        let generated = short.generated.as_ref().expect("short is generated");
        assert!(!generated.stored, "{}", server.name());
        assert_eq!((short.length, short.default.as_deref()), (Some(10), None));
        let properties = introspector
            .properties(session.as_mut(), ns, "notes")
            .await
            .unwrap()
            .expect("notes exists");
        let labels: Vec<(&str, &str)> = properties
            .extra
            .iter()
            .map(|(label, value)| (label.as_str(), value.as_str()))
            .collect();
        assert_eq!(labels[0], ("Engine", "InnoDB"), "{}", server.name());
        assert_eq!(labels[1].0, "Collation");
        assert_eq!(labels.len(), 2, "no auto-increment column: {labels:?}");
        assert!(properties.created.is_some(), "{properties:?}");
        exec(session.as_mut(), &format!("drop database {ns}")).await;
        session.close().await.unwrap();
    }
}

/// MySQL reads whether a check is enforced; MariaDB, which has no `NOT ENFORCED`, leaves it
/// unsaid. Neither keeps whether old rows were checked. Built by `root`, dropped afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn checks_enforced_or_not() {
    let ns = "qd_meta_checks";
    for server in Server::ALL {
        let mut session = server.connect_root().await;
        let off = if server.is_mariadb() {
            ""
        } else {
            " not enforced"
        };
        for sql in [
            format!("drop database if exists {ns}"),
            format!("create database {ns}"),
            format!(
                "create table {ns}.t (n integer, m integer, \
                 constraint t_plain check (n > 0), constraint t_off check (m > 0){off})"
            ),
        ] {
            exec(session.as_mut(), &sql).await;
        }
        let details = MySqlTarget::new(server)
            .driver()
            .introspector()
            .details(session.as_mut(), ns, "t")
            .await
            .unwrap()
            .expect("t exists");
        let marks: Vec<_> = details
            .keys
            .iter()
            .filter_map(|key| match &key.kind {
                KeyKind::Check {
                    expression,
                    enforced,
                    validated,
                } => Some((
                    key.name.as_deref(),
                    expression.contains('>'),
                    *enforced,
                    *validated,
                )),
                _ => None,
            })
            .collect();
        let expected = if server.is_mariadb() {
            [
                (Some("t_off"), true, None, None),
                (Some("t_plain"), true, None, None),
            ]
        } else {
            [
                (Some("t_off"), true, Some(false), None),
                (Some("t_plain"), true, Some(true), None),
            ]
        };
        assert_eq!(marks, expected, "{}", server.name());
        exec(session.as_mut(), &format!("drop database {ns}")).await;
        session.close().await.unwrap();
    }
}

/// What `SHOW GRANTS` says decides the limit: `TRIGGER` through the role in use, on the table, or
/// on the database by a name with wildcards takes it away, and the trigger is listed; `SELECT`
/// alone, with the role granted but not in use, keeps it, and no trigger is listed. Built by
/// `root`, dropped afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn trigger_privilege_decides_the_limit() {
    let ns = "qd_meta_grants";
    let user = "qd_meta_grants_user";
    let role = "qd_meta_grants_role";
    let account = format!("'{user}'@'%'");
    let wildcard = "`qd\\_meta\\_grant%`.*";
    for server in Server::ALL {
        let mut root = server.connect_root().await;
        let drop = [
            format!("drop database if exists {ns}"),
            format!("drop user if exists {account}"),
            format!("drop role if exists {role}"),
        ];
        for sql in drop.iter().cloned().chain([
            format!("create database {ns}"),
            format!("create table {ns}.t (id integer primary key)"),
            format!(
                "create trigger {ns}.t_touch after insert on {ns}.t \
                 for each row set @qd_t = new.id"
            ),
            format!("create user {account} identified by '{user}'"),
            format!("grant select on {ns}.t to {account}"),
            format!("create role {role}"),
            format!("grant trigger on {ns}.* to {role}"),
            format!("grant {role} to {account}"),
        ]) {
            exec(root.as_mut(), &sql).await;
        }
        let sees = async |set_role: bool| {
            let mut session = server.connect_as(user, ns).await;
            if set_role {
                exec(session.as_mut(), &format!("set role {role}")).await;
            }
            let introspector = MySqlTarget::new(server).driver().introspector();
            let properties = introspector
                .properties(session.as_mut(), ns, "t")
                .await
                .expect("properties")
                .expect("t is readable");
            let triggers = introspector
                .triggers(session.as_mut(), ns, "t")
                .await
                .expect("triggers")
                .expect("t is readable");
            session.close().await.unwrap();
            let limited = properties
                .limits
                .contains(&MetadataLimit::TriggersNeedPrivilege);
            (limited, triggers.len())
        };
        let name = server.name();
        assert_eq!(sees(false).await, (true, 0), "{name}: select only");
        assert_eq!(sees(true).await, (false, 1), "{name}: the role in use");
        for (grant, revoke) in [
            (
                format!("grant trigger on {ns}.t to {account}"),
                format!("revoke trigger on {ns}.t from {account}"),
            ),
            (
                format!("grant trigger on {wildcard} to {account}"),
                format!("revoke trigger on {wildcard} from {account}"),
            ),
        ] {
            exec(root.as_mut(), &grant).await;
            assert_eq!(sees(false).await, (false, 1), "{name}: {grant}");
            exec(root.as_mut(), &revoke).await;
        }
        assert_eq!(sees(false).await, (true, 0), "{name}: revoked again");
        for sql in &drop {
            exec(root.as_mut(), sql).await;
        }
        root.close().await.unwrap();
    }
}

/// Each text comes back unchanged in the default mode. Under `NO_BACKSLASH_ESCAPES` text with a
/// `\` comes back with it doubled, and the literal still ends where it should: one value.
#[tokio::test(flavor = "multi_thread")]
async fn literals_reach_the_server_intact() {
    let texts = [
        "",
        "it's",
        r"a\b",
        r"ends with \",
        r"\'; select 1; --",
        "two\nlines",
        "Říz káva 注文 🧾",
    ];
    for server in Server::ALL {
        let mut session = server.connect().await;
        for no_backslash_escapes in [false, true] {
            if no_backslash_escapes {
                exec(
                    session.as_mut(),
                    "set session sql_mode = concat(@@sql_mode, ',NO_BACKSLASH_ESCAPES')",
                )
                .await;
            }
            for text in texts {
                let sql = format!("select {}", qd_sql::quote_literal(text, DbKind::MySql));
                let rows = run(session.as_mut(), &sql).await.expect(&sql).1;
                let expected = if no_backslash_escapes {
                    text.replace('\\', r"\\")
                } else {
                    text.to_owned()
                };
                assert_eq!(
                    rows,
                    [vec![Value::Text(expected)]],
                    "{} {no_backslash_escapes}: {sql}",
                    server.name()
                );
            }
        }
        session.close().await.unwrap();
    }
}

/// `cargo test --release -p qd-driver-mysql --test introspect -- --ignored --nocapture`. Builds
/// `qd_meta_scale` the first time, then prints the timings.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "1,000-table timings"]
async fn scale_timings() {
    for server in Server::ALL {
        scale::measure(&MySqlTarget::new(server)).await;
    }
}

/// `cargo test --release -p qd-driver-mysql --test introspect wide -- --ignored --nocapture`: the
/// four reads of the Properties tab on a 101-column table with 21 foreign keys, and the references
/// of a table 300 others point at.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "wide table timings"]
async fn wide_timings() {
    for server in Server::ALL {
        wide::measure(&MySqlTarget::new(server)).await;
    }
}
