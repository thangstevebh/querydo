//! [`Introspector::create_table`](crate::Introspector::create_table) and
//! [`Introspector::table_facts`](crate::Introspector::table_facts): every table of the metadata
//! fixture made again in another namespace is the same table.

use qd_core::{KeyInfo, KeyKind, RelationDetails, RelationKind};

use super::meta::{MetaTarget, connect_admin, prepare};
use crate::{Session, TableScript, read_rows};

/// Where the tables are made again; dropped and created by the case.
pub const NAMESPACE: &str = "qd_meta_copy";

/// Runs what a copy runs on the target, in its order, without rows between.
pub async fn run_script(session: &mut dyn Session, script: &TableScript) {
    let mut statements: Vec<&String> = script.settings.iter().collect();
    for object in &script.shared {
        let found = run(session, &object.exists).await;
        if found.is_empty() {
            statements.push(&object.create);
        }
    }
    statements.extend(&script.table);
    statements.extend(script.after_rows.iter().map(|late| &late.sql));
    for sql in statements {
        run(session, sql).await;
    }
}

async fn run(session: &mut dyn Session, sql: &str) -> Vec<qd_core::Row> {
    read_rows(session, sql)
        .await
        .unwrap_or_else(|error| panic!("{error}\n{sql}"))
}

/// What tells a table from its copy apart from where it is: its own namespace, and the names the
/// server made up for constraints without one.
pub fn comparable(mut details: RelationDetails, namespace: &str) -> RelationDetails {
    let here = |text: &mut String| {
        for quoted in [
            format!("{namespace}."),
            format!("\"{namespace}\"."),
            format!("[{namespace}]."),
        ] {
            *text = text.replace(&quoted, "");
        }
    };
    let made_up = |name: &mut String| {
        if name.contains("__") {
            *name = "(made up)".to_owned();
        }
    };
    for column in &mut details.columns {
        here(&mut column.type_name);
        if let Some(default) = &mut column.default {
            here(default);
        }
        if let Some(expression) = column
            .generated
            .as_mut()
            .and_then(|g| g.expression.as_mut())
        {
            here(expression);
        }
    }
    for index in &mut details.indexes {
        made_up(&mut index.name);
    }
    for KeyInfo { name, kind, .. } in &mut details.keys {
        if let Some(name) = name {
            made_up(name);
        }
        match kind {
            KeyKind::Foreign { namespace: to, .. } if to == namespace => to.clear(),
            KeyKind::Check { expression, .. } => here(expression),
            _ => {}
        }
    }
    details
        .indexes
        .sort_by(|a, b| (&a.name, &a.columns).cmp(&(&b.name, &b.columns)));
    details
        .keys
        .sort_by_key(|key| (key.name.clone(), format!("{:?}", key.kind)));
    details
}

pub async fn tables_are_made_again_elsewhere(target: &dyn MetaTarget) {
    if !target.makes_tables() {
        return;
    }
    prepare(target).await;
    let mut session = connect_admin(target).await;
    let introspector = target.driver().introspector();
    let session = session.as_mut();
    let from = target.namespace();
    for sql in target.copy_namespace(NAMESPACE) {
        run(session, &sql).await;
    }
    for setting in qd_sql::copy_settings(session.kind()) {
        run(session, setting).await;
    }

    let facts = introspector
        .table_facts(session, &from)
        .await
        .expect("table facts");
    let tables: Vec<String> = introspector
        .relations(session, &from)
        .await
        .expect("relations")
        .into_iter()
        .filter(|relation| relation.kind == RelationKind::Table)
        .map(|relation| relation.name)
        .collect();
    let mut keys = Vec::new();
    for table in &tables {
        let script = introspector
            .create_table(session, &from, table, NAMESPACE)
            .await
            .unwrap_or_else(|error| panic!("{table}: {error}"))
            .unwrap_or_else(|| panic!("{table} is not there"));
        assert!(!script.columns.is_empty(), "{table}");
        assert!(script.missing.is_empty(), "{table}: {:?}", script.missing);
        // The facts name the same keys, where they point now.
        let known: Vec<(String, String)> = facts
            .get(table)
            .map(|facts| &facts.foreign_keys)
            .into_iter()
            .flatten()
            .map(|key| (key.name.clone(), key.relation.clone()))
            .collect();
        let written: Vec<(String, String)> = script
            .foreign_keys
            .iter()
            .map(|key| (key.name.clone(), key.relation.clone()))
            .collect();
        assert_eq!(known, written, "{table}");
        for key in &script.foreign_keys {
            assert_eq!(key.namespace, NAMESPACE, "{table}");
        }
        run_script(session, &script).await;
        keys.extend(script.foreign_keys);
    }
    for sql in keys.iter().flat_map(|key| &key.sql) {
        run(session, sql).await;
    }

    for table in &tables {
        let mut read = Vec::new();
        for namespace in [from.as_str(), NAMESPACE] {
            let details = introspector
                .details(session, namespace, table)
                .await
                .unwrap_or_else(|error| panic!("{namespace}.{table}: {error}"))
                .unwrap_or_else(|| panic!("{namespace}.{table} is not there"));
            read.push(comparable(details, namespace));
        }
        assert_eq!(read[1], read[0], "{table}");
    }
    let mut comments = Vec::new();
    for namespace in [from.as_str(), NAMESPACE] {
        comments.push(
            introspector
                .relations(session, namespace)
                .await
                .expect("relations")
                .into_iter()
                .filter(|relation| relation.kind == RelationKind::Table)
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(comments[1], comments[0]);

    for missing in ["no_such_table", "child_names"] {
        let script = introspector
            .create_table(session, &from, missing, NAMESPACE)
            .await
            .unwrap_or_else(|error| panic!("{missing}: {error}"));
        assert_eq!(script, None, "{missing}");
    }
}
