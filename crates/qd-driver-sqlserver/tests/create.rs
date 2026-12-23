//! A table made again in another schema, what the catalog hides from an account without
//! `VIEW DEFINITION`, and the period columns of a temporal table; graph tables are not made again.

mod common;

use common::{Server, SqlServerTarget, connect_with, exec, int, run};
use qd_core::{Error, Value};
use qd_driver::conformance::Target;
use qd_driver::conformance::copy::run_script;
use qd_driver::conformance::meta::{MetaTarget, prepare};
use qd_driver::{AfterRowsKind, Loses, Session, TableScript};

const FROM: &str = "qd_make ]from";
const INTO: &str = "qd_make_into";
const TABLES: [&str; 8] = [
    "everything",
    "everything_history",
    "parent",
    "columns",
    "xml_one",
    "split",
    "knows",
    "person",
];

fn bracket(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

async fn clean(session: &mut dyn Session) {
    let mut statements = Vec::new();
    for schema in [FROM, INTO] {
        let s = bracket(schema);
        statements.push(format!(
            "if exists (select 1 from sys.tables where schema_id = schema_id(N'{schema}') \
               and name = 'everything' and temporal_type = 2) \
             alter table {s}.everything set (system_versioning = off)"
        ));
        for key in ["at_home", "late_key"] {
            statements.push(format!(
                "if object_id(N'{s}.everything') is not null \
                 alter table {s}.everything drop constraint if exists {key}"
            ));
        }
        statements.extend(TABLES.map(|table| format!("drop table if exists {s}.{table}")));
        statements.push(format!("drop sequence if exists {s}.ids"));
        statements.push(format!("drop type if exists {s}.[phone no]"));
        statements.push(format!("drop schema if exists {s}"));
    }
    statements.push(
        "if exists (select 1 from sys.partition_schemes where name = 'qd_make_scheme') \
         drop partition scheme qd_make_scheme"
            .to_owned(),
    );
    statements.push(
        "if exists (select 1 from sys.partition_functions where name = 'qd_make_parts') \
         drop partition function qd_make_parts"
            .to_owned(),
    );
    for sql in statements {
        exec(session, &sql).await;
    }
}

async fn script(session: &mut dyn Session, table: &str) -> TableScript {
    SqlServerTarget::new(Server::SqlServer2022)
        .driver()
        .introspector()
        .create_table(session, FROM, table, INTO)
        .await
        .unwrap_or_else(|error| panic!("{table}: {error}"))
        .unwrap_or_else(|| panic!("{table} is not there"))
}

#[tokio::test(flavor = "multi_thread")]
async fn everything_a_table_uses_goes_with_it() {
    let mut session = Server::SqlServer2022.connect().await;
    let session = session.as_mut();
    clean(session).await;
    let s = bracket(FROM);
    for sql in [
        format!("create schema {s}"),
        format!("create schema {INTO}"),
        format!("create type {s}.[phone no] from varchar(20) not null"),
        format!("create sequence {s}.ids as int start with 10 increment by 5 maxvalue 900 cache 7"),
        format!("create table {s}.parent (id int not null primary key)"),
        format!(
            "create table {s}.everything ( \
               id int identity(100, 5) not null constraint [the ]] key] primary key, \
               shared int not null constraint asks default (next value for {s}.ids), \
               phone {s}.[phone no], \
               label nvarchar(30) collate Latin1_General_BIN2, \
               plain varchar(30), \
               size int, \
               twice as (size * 2) persisted, \
               v rowversion, \
               parent int, \
               since datetime2(3) generated always as row start hidden not null, \
               until datetime2(3) generated always as row end hidden not null, \
               period for system_time (since, until)) \
             with (system_versioning = on (history_table = {s}.everything_history))"
        ),
        format!("insert into {s}.everything (phone, size) values ('1', 1), ('2', 2)"),
        format!("insert into {s}.parent values (1)"),
        format!(
            "alter table {s}.everything with nocheck add constraint late check (size > 5), \
               constraint late_key foreign key (size) references {s}.parent (id), \
               constraint at_home foreign key (parent) references {s}.parent (id)"
        ),
        format!("alter table {s}.everything nocheck constraint late_key"),
        format!(
            "exec sys.sp_addextendedproperty N'MS_Description', N'it''s everything', \
             N'SCHEMA', N'{FROM}', N'TABLE', N'everything'"
        ),
        format!(
            "exec sys.sp_addextendedproperty N'MS_Description', N'in cm — ẁ', \
             N'SCHEMA', N'{FROM}', N'TABLE', N'everything', N'COLUMN', N'size'"
        ),
        format!("create table {s}.columns (a int, b int, c int)"),
        format!("create clustered columnstore index all_of_it on {s}.columns"),
        format!("create table {s}.xml_one (id int not null primary key, x xml, a int, b int)"),
        format!("create primary xml index xml_x on {s}.xml_one (x)"),
        format!("create nonclustered columnstore index some_of_it on {s}.xml_one (a, b)"),
        "create partition function qd_make_parts (int) as range for values (10)".to_owned(),
        "create partition scheme qd_make_scheme as partition qd_make_parts all to ([primary])"
            .to_owned(),
        format!("create table {s}.split (id int) on qd_make_scheme (id)"),
        format!("create table {s}.person (id int not null primary key) as node"),
        format!("create table {s}.knows (since int) as edge"),
    ] {
        exec(session, &sql).await;
    }

    let parent = script(session, "parent").await;
    run_script(session, &parent).await;
    let everything = script(session, "everything").await;
    let shared: Vec<&str> = everything
        .shared
        .iter()
        .map(|object| object.create.as_str())
        .collect();
    assert_eq!(
        shared,
        [
            "create type [qd_make_into].[phone no] from varchar(20) not null",
            // 10 and 15 are gone.
            "create sequence [qd_make_into].[ids] as int start with 20 increment by 5 \
             minvalue -2147483648 maxvalue 900 no cycle cache 7",
        ]
    );
    let late: Vec<(AfterRowsKind, &str)> = everything
        .after_rows
        .iter()
        .map(|late| (late.kind, late.name.as_str()))
        .collect();
    assert_eq!(late, [(AfterRowsKind::Check, "late")]);
    let computed: Vec<&str> = everything
        .columns
        .iter()
        .filter(|column| column.is_computed(qd_core::DbKind::SqlServer))
        .map(|column| column.name.as_str())
        .collect();
    assert_eq!(computed, ["twice", "v"], "the period is copied as it was");
    let before_rows = TableScript {
        after_rows: Vec::new(),
        ..everything.clone()
    };
    run_script(session, &before_rows).await;
    // A row both constraints would refuse, as the source has it.
    exec(
        session,
        &format!(
            "insert into {INTO}.everything (phone, size, since, until) \
             values ('1', 1, '2020-01-01', '9999-12-31')"
        ),
    )
    .await;
    let after_rows = everything.after_rows.iter().map(|late| &late.sql);
    let keys = everything.foreign_keys.iter().flat_map(|key| &key.sql);
    for sql in after_rows.chain(keys) {
        exec(session, sql).await;
    }
    for (sql, expected) in [
        (
            format!(
                "select count(*) from sys.foreign_keys where schema_id = schema_id('{INTO}') \
                     and name = 'late_key' and is_disabled = 1 and is_not_trusted = 1"
            ),
            1,
        ),
        (
            format!(
                "select count(*) from sys.foreign_keys where schema_id = schema_id('{INTO}') \
                     and name = 'at_home' and is_disabled = 0"
            ),
            1,
        ),
        (
            format!(
                "select count(*) from sys.check_constraints \
                     where schema_id = schema_id('{INTO}') and name = 'late' \
                     and is_not_trusted = 1 and is_disabled = 0"
            ),
            1,
        ),
        (
            format!(
                "select cast(temporal_type as int) from sys.tables \
                     where schema_id = schema_id('{INTO}') and name = 'everything'"
            ),
            0,
        ),
        (
            format!(
                "select count(*) from sys.extended_properties p \
                     join sys.tables t on t.object_id = p.major_id \
                     where t.schema_id = schema_id('{INTO}') \
                     and cast(p.value as nvarchar(99)) in (N'it''s everything', N'in cm — ẁ')"
            ),
            2,
        ),
        (
            format!(
                "select count(*) from sys.columns where object_id = \
                       object_id('{INTO}.everything') and (name = 'label' \
                       and collation_name = 'Latin1_General_BIN2' or name = 'plain' \
                       and collation_name = databasepropertyex(db_name(), 'Collation'))"
            ),
            2,
        ),
        (format!("select shared from {INTO}.everything"), 20),
        (format!("select id from {INTO}.everything"), 100),
    ] {
        assert_eq!(int(session, &sql).await, i64::from(expected), "{sql}");
    }

    for table in ["columns", "split"] {
        let script = script(session, table).await;
        assert!(script.missing.is_empty());
        run_script(session, &script).await;
    }
    let one = script(session, "xml_one").await;
    let missing: Vec<&str> = one.missing.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(missing, ["xml_x"]);
    run_script(session, &one).await;
    let kinds = format!(
        "select count(*) from sys.indexes i join sys.tables t on t.object_id = i.object_id \
         where t.schema_id = schema_id('{INTO}') \
           and (i.name = 'all_of_it' and i.type = 5 or i.name = 'some_of_it' and i.type = 6)"
    );
    assert_eq!(int(session, &kinds).await, 2);

    let target = SqlServerTarget::new(Server::SqlServer2022);
    let introspector = target.driver().introspector();
    let facts = introspector
        .table_facts(session, FROM)
        .await
        .expect("facts");
    let said: Vec<(&str, Option<Loses>, Option<&str>)> = facts
        .iter()
        .map(|(name, facts)| (name.as_str(), facts.loses, facts.refused.as_deref()))
        .collect();
    assert_eq!(
        said,
        [
            ("everything", Some(Loses::Versions), None),
            ("knows", None, Some("it is a graph table")),
            ("person", None, Some("it is a graph table")),
            ("split", Some(Loses::Partitions), None),
        ]
    );

    let period: Vec<(String, Option<String>)> = introspector
        .columns(session, FROM, &["everything"])
        .await
        .expect("columns")
        .remove("everything")
        .expect("everything")
        .into_iter()
        .filter(|column| column.type_name.starts_with("datetime2"))
        .map(|column| (column.name, column.generated.and_then(|g| g.expression)))
        .collect();
    assert_eq!(
        period,
        [
            ("since".to_owned(), Some("row start".to_owned())),
            ("until".to_owned(), Some("row end".to_owned())),
        ]
    );
    clean(session).await;
}

/// The catalog hides the parts, so nothing is made up from what is left.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_without_view_definition_is_told_so() {
    let target = SqlServerTarget::new(Server::SqlServer2022);
    prepare(&target).await;
    let ns = target.namespace();
    let (config, secret) = target.restricted().expect("a reader");
    let mut session = connect_with(&config, secret.as_ref()).await;
    let session = session.as_mut();
    let introspector = target.driver().introspector();
    for name in ["child", "child_names"] {
        let ddl = introspector
            .ddl(session, &ns, name)
            .await
            .expect("ddl")
            .expect("it is there");
        assert_eq!(
            ddl,
            format!(
                "-- [{ns}].[{name}]: this account may not see its definition: it needs the VIEW \
                 DEFINITION permission.\n"
            )
        );
    }
    let error = introspector
        .create_table(session, &ns, "child", "dbo")
        .await
        .expect_err("half a table");
    assert!(matches!(&error, Error::Unsupported(why) if why.contains("VIEW DEFINITION")));
    let facts = introspector.table_facts(session, &ns).await.expect("facts");
    for name in ["parent", "child", "gauge"] {
        assert!(
            facts[name]
                .refused
                .as_deref()
                .is_some_and(|why| why.contains("VIEW DEFINITION")),
            "{name}"
        );
    }
    let (_, rows) = run(session, &format!("select count(*) from [{ns}].gauge"))
        .await
        .expect("it may still read");
    assert_eq!(rows[0][0], Value::Int(1));
}
