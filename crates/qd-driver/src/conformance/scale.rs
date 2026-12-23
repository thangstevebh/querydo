//! A schema of 1,000 tables, to time the introspector:
//! - tables `t0001` … `t1000`: `id` integer primary key and 19 columns of assorted types, one
//!   index on `c09`; every even table has `prev_id`, a foreign key to the table before it;
//! - views `v01` … `v50`, three columns each;
//! - tables `CamelCase`, `with space`, `Order`, three columns each.
//!
//! That is 1,053 relations and 20,659 columns.

use std::time::{Duration, Instant};

use qd_core::DbKind;

use super::connect;
use super::meta::{MetaTarget, connect_admin};
use crate::read_rows;

/// Unless [`MetaTarget::scale_namespace`] says otherwise.
pub const NAMESPACE: &str = "qd_meta_scale";
pub const RELATIONS: usize = 1_053;
pub const COLUMNS: usize = 20_659;
const TABLES: usize = 1_000;
const VIEWS: usize = 50;
const QUOTED: [&str; 3] = ["CamelCase", "with space", "Order"];
const RUNS: usize = 3;
/// The sizes of a schema of 1,000 tables come within this.
const SIZES_LIMIT: Duration = Duration::from_secs(1);

/// Statements that build the schema in the empty `namespace`.
pub fn statements(kind: DbKind, namespace: &str) -> Vec<String> {
    let types = types(kind);
    let name = |table: &str| format!("{namespace}.{}", ident(kind, table));
    // SQLite resolves names inside a schema object against that object's own database.
    let reference = |table: &str| match kind {
        DbKind::Sqlite => ident(kind, table),
        _ => name(table),
    };
    let mut out = Vec::new();
    for i in 1..=TABLES {
        let table = format!("t{i:04}");
        let mut columns = vec!["id integer primary key".to_owned()];
        columns.extend(
            types
                .iter()
                .enumerate()
                .map(|(c, ty)| format!("c{:02} {ty}", c + 1)),
        );
        if i % 2 == 0 {
            let previous = reference(&format!("t{:04}", i - 1));
            match kind {
                // MySQL takes `REFERENCES` on a column and ignores it.
                DbKind::MySql => {
                    columns.push("prev_id integer".to_owned());
                    columns.push(format!("foreign key (prev_id) references {previous}(id)"));
                }
                _ => columns.push(format!("prev_id integer references {previous}(id)")),
            }
        }
        out.push(format!(
            "create table {} ({})",
            name(&table),
            columns.join(", ")
        ));
        out.push(match kind {
            DbKind::Sqlite => format!("create index {namespace}.{table}_c09 on {table} (c09)"),
            _ => format!("create index {table}_c09 on {} (c09)", name(&table)),
        });
    }
    for v in 1..=VIEWS {
        out.push(format!(
            "create view {} as select id, c01, c09 from {}",
            name(&format!("v{v:02}")),
            reference(&format!("t{:04}", v * (TABLES / VIEWS)))
        ));
    }
    for table in QUOTED {
        out.push(format!(
            "create table {} (id integer primary key, {} text, x integer)",
            name(table),
            ident(kind, "Value")
        ));
    }
    out
}

/// Builds the schema unless it is there already (counted by its relations), then times each
/// introspector call [`RUNS`] times and prints the timings. Run with `--nocapture` to see them.
pub async fn measure(target: &dyn MetaTarget) {
    let kind = target.driver().kind();
    let introspector = target.driver().introspector();
    let ns = target.scale_namespace();
    let mut session = connect(target).await;
    let present = introspector
        .relations(session.as_mut(), &ns)
        .await
        .expect("relations")
        .len();
    if present != RELATIONS {
        let started = Instant::now();
        let mut admin = connect_admin(target).await;
        let build = target
            .reset_namespace(&ns)
            .into_iter()
            .chain(statements(kind, &ns));
        for sql in build {
            if let Err(error) = read_rows(admin.as_mut(), &sql).await {
                panic!("scale statement failed: {error}\n{sql}");
            }
        }
        admin.close().await.expect("close");
        println!("built {ns} in {:.1} s", started.elapsed().as_secs_f64());
    }

    let server = session.server().clone();
    println!("{} {}, {RUNS} runs each", server.product, server.version);
    let mut report = Vec::new();

    let mut times = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        let namespaces = introspector
            .namespaces(session.as_mut())
            .await
            .expect("namespaces");
        times.push(started.elapsed());
        assert!(namespaces.iter().any(|n| n.name == ns));
    }
    report.push(("namespaces", times));

    let mut times = Vec::new();
    let mut names = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        let relations = introspector
            .relations(session.as_mut(), &ns)
            .await
            .expect("relations");
        times.push(started.elapsed());
        assert_eq!(relations.len(), RELATIONS);
        names = relations.into_iter().map(|r| r.name).collect();
    }
    report.push(("relations (1,053)", times));

    let all: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut times = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        let columns = introspector
            .columns(session.as_mut(), &ns, &all)
            .await
            .expect("columns");
        times.push(started.elapsed());
        assert_eq!(columns.len(), RELATIONS);
        assert_eq!(columns.values().map(Vec::len).sum::<usize>(), COLUMNS);
    }
    report.push(("columns of every relation (20,659)", times));

    let mut times = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        let columns = introspector
            .columns(session.as_mut(), &ns, &["t0500"])
            .await
            .expect("columns");
        times.push(started.elapsed());
        assert_eq!(columns["t0500"].len(), 21);
    }
    report.push(("columns of one table (21)", times));

    let mut times = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        let details = introspector
            .details(session.as_mut(), &ns, "t0500")
            .await
            .expect("details")
            .expect("t0500 exists");
        times.push(started.elapsed());
        assert_eq!(details.columns.len(), 21);
        assert!(details.keys.len() >= 2, "{:?}", details.keys);
    }
    report.push(("details of one table", times));

    let mut times = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        let ddl = introspector
            .ddl(session.as_mut(), &ns, "t0500")
            .await
            .expect("ddl");
        times.push(started.elapsed());
        assert!(ddl.is_some());
    }
    report.push(("DDL of one table", times));

    let mut times = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        let sizes = introspector
            .table_sizes(session.as_mut(), &ns)
            .await
            .expect("table sizes");
        times.push(started.elapsed());
        assert_eq!(sizes.len(), TABLES + QUOTED.len(), "one size a table");
    }
    let sizes_took = times.iter().max().copied().unwrap_or_default();
    report.push(("sizes of every table (1,003)", times));

    for (label, times) in report {
        let times: Vec<String> = times.iter().map(|t| millis(*t)).collect();
        println!("{label:<36} {}", times.join("  "));
    }
    session.close().await.expect("close");
    assert!(
        sizes_took < SIZES_LIMIT,
        "sizes of 1,000 tables took {}, over {}",
        millis(sizes_took),
        millis(SIZES_LIMIT)
    );
}

fn millis(duration: Duration) -> String {
    format!("{:>7.1} ms", duration.as_secs_f64() * 1_000.0)
}

fn ident(kind: DbKind, name: &str) -> String {
    let plain = name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    match kind {
        _ if plain => name.to_owned(),
        DbKind::MySql => format!("`{name}`"),
        DbKind::Postgres | DbKind::Sqlite => format!("\"{name}\""),
        DbKind::SqlServer => format!("[{name}]"),
    }
}

/// The 19 columns after `id`, the same mix on every database.
fn types(kind: DbKind) -> [&'static str; 19] {
    match kind {
        DbKind::Postgres => [
            "integer",
            "bigint",
            "smallint",
            "numeric(12,2)",
            "real",
            "double precision",
            "boolean",
            "text",
            "varchar(100)",
            "char(10)",
            "date",
            "timestamp",
            "timestamptz",
            "time",
            "uuid",
            "jsonb",
            "bytea",
            "interval",
            "inet",
        ],
        DbKind::MySql => [
            "int",
            "bigint",
            "smallint",
            "decimal(12,2)",
            "float",
            "double",
            "tinyint(1)",
            "text",
            "varchar(100)",
            "char(10)",
            "date",
            "datetime",
            "timestamp null",
            "time",
            "char(36)",
            "json",
            "blob",
            "varchar(20)",
            "varchar(45)",
        ],
        DbKind::Sqlite => [
            "integer",
            "integer",
            "integer",
            "numeric",
            "real",
            "real",
            "boolean",
            "text",
            "varchar(100)",
            "char(10)",
            "date",
            "timestamp",
            "timestamp",
            "time",
            "text",
            "text",
            "blob",
            "text",
            "text",
        ],
        DbKind::SqlServer => [
            "int",
            "bigint",
            "smallint",
            "decimal(12,2)",
            "real",
            "float",
            "bit",
            "nvarchar(max)",
            "varchar(100)",
            "char(10)",
            "date",
            "datetime2",
            "datetimeoffset",
            "time",
            "uniqueidentifier",
            "nvarchar(max)",
            "varbinary(max)",
            "varchar(20)",
            "varchar(45)",
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_match_the_docs() {
        for kind in [
            DbKind::Postgres,
            DbKind::MySql,
            DbKind::Sqlite,
            DbKind::SqlServer,
        ] {
            let statements = statements(kind, NAMESPACE);
            let tables = statements
                .iter()
                .filter(|s| s.starts_with("create table"))
                .count();
            let views = statements
                .iter()
                .filter(|s| s.starts_with("create view"))
                .count();
            assert_eq!(tables + views, RELATIONS, "{kind:?}");
            let columns: usize = statements
                .iter()
                .filter(|s| s.starts_with("create table"))
                .map(|s| s.matches(", ").count() + 1 - s.matches("foreign key").count())
                .sum::<usize>()
                + views * 3;
            assert_eq!(columns, COLUMNS, "{kind:?}");
        }
    }
}
