//! A wide table and a table many others point at, to time the reads of columns and references:
//! - `wide`, 101 columns: `id` filled by the database; `c001`–`c075` in five rotating types,
//!   every tenth a text with a collation of its own; `c076` long text; `c077` stored as
//!   `c002 * 2`; `pa`, `pb`; `ref01`–`ref20`; `code`. One unique key, two checks, a two-column
//!   foreign key to `pair` and 20 to `ref_01` … `ref_20` with rotating rules: 21 foreign keys.
//!   Indexes: plain, descending, partial and `include` where the database has them. Two
//!   triggers;
//! - `hub`, which `child_001` … `child_300` point at.
//!
//! That is 323 tables.

use std::time::{Duration, Instant};

use qd_core::{DbKind, KeyKind};

use super::connect;
use super::meta::{MetaTarget, connect_admin};
use crate::read_rows;

/// Unless [`MetaTarget::wide_namespace`] says otherwise.
pub const NAMESPACE: &str = "qd_meta_wide";
pub const TABLES: usize = 323;
pub const WIDE_COLUMNS: usize = 101;
const CHILDREN: usize = 300;
const RUNS: usize = 3;
/// What the Properties tab may wait for its four reads.
pub const PROPERTIES_LIMIT: Duration = Duration::from_secs(1);

/// Statements that build the schema in the empty `namespace`.
pub fn statements(kind: DbKind, namespace: &str) -> Vec<String> {
    let name = |table: &str| format!("{namespace}.{table}");
    // SQLite resolves names inside a schema object against that object's own database.
    let target = |table: &str| match kind {
        DbKind::Sqlite => table.to_owned(),
        _ => name(table),
    };
    let index = |index: &str, table: &str, terms: &str| match kind {
        DbKind::Sqlite => format!("create index {namespace}.{index} on {table} ({terms})"),
        _ => format!("create index {index} on {} ({terms})", name(table)),
    };
    let (text, number, timestamp, boolean, long) = match kind {
        DbKind::Postgres => (
            "varchar(40)",
            "numeric(12,2)",
            "timestamp",
            "boolean",
            "text",
        ),
        DbKind::MySql => (
            "varchar(40)",
            "decimal(12,2)",
            "datetime(6)",
            "boolean",
            "text",
        ),
        DbKind::SqlServer => (
            "nvarchar(40)",
            "decimal(12,2)",
            "datetime2",
            "bit",
            "nvarchar(max)",
        ),
        DbKind::Sqlite => (
            "varchar(40)",
            "numeric(12,2)",
            "timestamp",
            "boolean",
            "text",
        ),
    };
    let collation = match kind {
        DbKind::Postgres => " collate \"C\"",
        DbKind::MySql => " collate utf8mb4_bin",
        DbKind::SqlServer => " collate Latin1_General_BIN2",
        DbKind::Sqlite => " collate nocase",
    };

    let mut out = Vec::new();
    for table in std::iter::once("hub".to_owned()).chain((1..=20).map(|i| format!("ref_{i:02}"))) {
        out.push(format!(
            "create table {} (id integer primary key, name {text})",
            name(&table)
        ));
    }
    out.push(format!(
        "create table {} (a integer not null, b integer not null, primary key (a, b))",
        name("pair")
    ));

    let mut columns = vec![
        match kind {
            DbKind::Postgres => "id integer generated always as identity primary key",
            DbKind::MySql => "id integer auto_increment primary key",
            DbKind::SqlServer => "id int identity(1,1) primary key",
            DbKind::Sqlite => "id integer primary key autoincrement",
        }
        .to_owned(),
    ];
    for i in 1..=75 {
        let ty = match i % 5 {
            1 => {
                let collate = if i % 10 == 1 { collation } else { "" };
                let default = if i % 3 == 0 {
                    " not null default 'x'"
                } else {
                    ""
                };
                format!("{text}{collate}{default}")
            }
            2 if i % 4 == 2 => format!("{number} default 0"),
            2 => number.to_owned(),
            3 => "integer".to_owned(),
            4 => timestamp.to_owned(),
            _ => boolean.to_owned(),
        };
        columns.push(format!("c{i:03} {ty}"));
    }
    columns.push(format!("c076 {long}"));
    columns.push(
        match kind {
            DbKind::Postgres => "c077 numeric(13,2) generated always as (c002 * 2) stored",
            DbKind::MySql => "c077 decimal(13,2) generated always as (c002 * 2) stored",
            DbKind::SqlServer => "c077 as (c002 * 2) persisted",
            DbKind::Sqlite => "c077 numeric generated always as (c002 * 2) stored",
        }
        .to_owned(),
    );
    columns.push("pa integer".to_owned());
    columns.push("pb integer".to_owned());
    columns.extend((1..=20).map(|i| format!("ref{i:02} integer")));
    columns.push(format!("code {text}"));
    columns.extend([
        "constraint wide_code_key unique (code)".to_owned(),
        "constraint wide_c003_check check (c003 >= 0)".to_owned(),
        "constraint wide_c008_check check (c008 < 1000000)".to_owned(),
        format!(
            "constraint wide_pair_fk foreign key (pa, pb) references {} (a, b)",
            target("pair")
        ),
    ]);
    // SQL Server has no `RESTRICT`.
    let restrict = match kind {
        DbKind::SqlServer => "on delete no action",
        _ => "on delete restrict",
    };
    let rules = [
        "on update cascade",
        "on delete cascade",
        "on delete set null",
        "on delete no action",
        restrict,
    ];
    for i in 1..=20 {
        columns.push(format!(
            "constraint wide_ref{i:02}_fk foreign key (ref{i:02}) references {} (id) {}",
            target(&format!("ref_{i:02}")),
            rules[i % 5]
        ));
    }
    out.push(format!(
        "create table {} (\n  {}\n)",
        name("wide"),
        columns.join(",\n  ")
    ));

    out.push(index("wide_c001", "wide", "c001"));
    out.push(index("wide_c003_desc", "wide", "c003 desc, c004"));
    if kind != DbKind::MySql {
        out.push(format!(
            "{} where c008 > 0",
            index("wide_partial", "wide", "c008")
        ));
    }
    if matches!(kind, DbKind::Postgres | DbKind::SqlServer) {
        out.push(format!(
            "{} include (c011, c016)",
            index("wide_include", "wide", "c013")
        ));
    }
    out.extend(triggers(kind, namespace));

    for i in 1..=CHILDREN {
        out.push(format!(
            "create table {} (id integer primary key, hub_id integer, \
             foreign key (hub_id) references {} (id))",
            name(&format!("child_{i:03}")),
            target("hub")
        ));
    }
    out
}

fn triggers(kind: DbKind, ns: &str) -> Vec<String> {
    match kind {
        DbKind::Postgres => vec![
            format!(
                "create function {ns}.wide_touch() returns trigger language plpgsql \
                 as $$ begin new.c004 := now(); return new; end $$"
            ),
            format!(
                "create trigger wide_touch before insert or update of c001, c002 on {ns}.wide \
                 for each row execute function {ns}.wide_touch()"
            ),
            format!(
                "create function {ns}.wide_note() returns trigger language plpgsql \
                 as $$ begin return null; end $$"
            ),
            format!(
                "create trigger wide_note after delete on {ns}.wide \
                 for each statement execute function {ns}.wide_note()"
            ),
            format!("alter table {ns}.wide disable trigger wide_note"),
        ],
        DbKind::MySql => vec![
            format!(
                "create trigger {ns}.wide_touch before insert on {ns}.wide \
                 for each row set new.c004 = now(6)"
            ),
            format!(
                "create trigger {ns}.wide_note after delete on {ns}.wide \
                 for each row set @qd_wide = old.id"
            ),
        ],
        DbKind::SqlServer => vec![
            format!(
                "create trigger {ns}.wide_touch on {ns}.wide after insert, update \
                 as begin set nocount on; end"
            ),
            format!(
                "create trigger {ns}.wide_note on {ns}.wide after delete \
                 as begin set nocount on; end"
            ),
            format!("disable trigger {ns}.wide_note on {ns}.wide"),
        ],
        DbKind::Sqlite => vec![
            format!(
                "create trigger {ns}.wide_touch after insert on wide \
                 begin update wide set c004 = current_timestamp where id = new.id; end"
            ),
            format!(
                "create trigger {ns}.wide_note before delete on wide when old.id < 0 \
                 begin select raise(abort, 'no'); end"
            ),
        ],
    }
}

/// Builds the schema unless it is there already (counted by its relations), then times the
/// four reads of the Properties tab and the DDL of `wide`, and the references of `hub`,
/// [`RUNS`] times each, prints the timings, and checks the four reads take less than
/// [`PROPERTIES_LIMIT`] together. Run with `--nocapture` to see them.
pub async fn measure(target: &dyn MetaTarget) {
    let kind = target.driver().kind();
    let introspector = target.driver().introspector();
    let ns = target.wide_namespace();
    let mut session = connect(target).await;
    let present = introspector
        .relations(session.as_mut(), &ns)
        .await
        .expect("relations")
        .len();
    if present != TABLES {
        let started = Instant::now();
        let mut admin = connect_admin(target).await;
        let build = target
            .reset_namespace(&ns)
            .into_iter()
            .chain(statements(kind, &ns));
        for sql in build {
            if let Err(error) = read_rows(admin.as_mut(), &sql).await {
                panic!("wide statement failed: {error}\n{sql}");
            }
        }
        admin.close().await.expect("close");
        println!("built {ns} in {:.1} s", started.elapsed().as_secs_f64());
    }

    let server = session.server().clone();
    println!("{} {}, {RUNS} runs each", server.product, server.version);
    let labels = [
        "details of wide (101 columns)",
        "references of wide",
        "triggers of wide",
        "properties of wide",
        "the four together",
        "DDL of wide",
        "references of hub (300)",
    ];
    let mut times: Vec<Vec<Duration>> = vec![Vec::new(); labels.len()];
    for _ in 0..RUNS {
        let started = Instant::now();
        let details = introspector
            .details(session.as_mut(), &ns, "wide")
            .await
            .expect("details")
            .expect("wide exists");
        times[0].push(started.elapsed());
        assert_eq!(details.columns.len(), WIDE_COLUMNS);
        let foreign = details
            .keys
            .iter()
            .filter(|key| matches!(key.kind, KeyKind::Foreign { .. }))
            .count();
        assert_eq!(foreign, 21, "{:?}", details.keys);

        let at = Instant::now();
        let references = introspector
            .references(session.as_mut(), &ns, "wide")
            .await
            .expect("references")
            .expect("wide exists");
        times[1].push(at.elapsed());
        assert!(references.is_empty(), "{references:?}");

        let at = Instant::now();
        let triggers = introspector
            .triggers(session.as_mut(), &ns, "wide")
            .await
            .expect("triggers")
            .expect("wide exists");
        times[2].push(at.elapsed());
        assert_eq!(triggers.len(), 2, "{triggers:?}");

        let at = Instant::now();
        introspector
            .properties(session.as_mut(), &ns, "wide")
            .await
            .expect("properties")
            .expect("wide exists");
        times[3].push(at.elapsed());
        times[4].push(started.elapsed());

        let at = Instant::now();
        let ddl = introspector
            .ddl(session.as_mut(), &ns, "wide")
            .await
            .expect("ddl");
        times[5].push(at.elapsed());
        assert!(ddl.is_some());

        let at = Instant::now();
        let references = introspector
            .references(session.as_mut(), &ns, "hub")
            .await
            .expect("references")
            .expect("hub exists");
        times[6].push(at.elapsed());
        assert_eq!(references.len(), CHILDREN);
    }
    for (label, times) in labels.iter().zip(&times) {
        let shown: Vec<String> = times.iter().map(|t| millis(*t)).collect();
        println!("{label:<36} {}", shown.join("  "));
    }
    let slowest = times[4].iter().max().copied().unwrap_or_default();
    assert!(
        slowest < PROPERTIES_LIMIT,
        "the four reads of the Properties tab took {}",
        millis(slowest)
    );
    session.close().await.expect("close");
}

fn millis(duration: Duration) -> String {
    format!("{:>7.1} ms", duration.as_secs_f64() * 1_000.0)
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
            assert_eq!(tables, TABLES, "{kind:?}");
            let wide = statements
                .iter()
                .find(|s| s.starts_with(&format!("create table {NAMESPACE}.wide ")))
                .expect("wide");
            let columns = wide
                .lines()
                .filter(|line| line.starts_with("  ") && !line.trim().starts_with("constraint"))
                .count();
            assert_eq!(columns, WIDE_COLUMNS, "{kind:?}");
            assert_eq!(wide.matches("foreign key").count(), 21, "{kind:?}");
        }
    }
}
