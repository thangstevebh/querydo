//! Metadata from `sqlite_schema` and the `pragma_*` table functions, read with the session's own
//! statements. Names reach SQLite as literals from `qd_sql::quote_literal`. Only
//! `"ns".sqlite_schema` takes a namespace where SQLite has no string form: it goes there quoted,
//! once `pragma_database_list` has it.
//!
//! Constraint names, check expressions and index expressions live only in the `CREATE` text;
//! [`schema_sql`] reads them from there.

use std::collections::{BTreeMap, HashMap};

use qd_core::{
    AutoKind, ColumnInfo, DbKind, Error, FkAction, Generated, IndexInfo, KeyInfo, KeyKind,
    Namespace, Reference, Relation, RelationDetails, RelationKind, RelationProperties, Result,
    TableSize, TriggerInfo,
};
use qd_driver::{
    AfterRows, AfterRowsKind, BoxFuture, Cells, Introspector, Session, TableFacts, TableScript,
    read_rows, unexpected,
};

use crate::schema_sql::{self, Constraint, TableColumns};

pub(crate) struct SqliteIntrospector;

const VIRTUAL: &str = "it is a virtual table";

impl Introspector for SqliteIntrospector {
    fn namespaces<'a>(
        &'a self,
        session: &'a mut dyn Session,
    ) -> BoxFuture<'a, Result<Vec<Namespace>>> {
        Box::pin(async move {
            // Every connection has `temp`; it shows once it holds something.
            let sql = "select name from pragma_database_list \
                       where name <> 'temp' or exists (select 1 from temp.sqlite_schema)";
            let mut namespaces = read_rows(session, sql)
                .await?
                .into_iter()
                .map(|row| {
                    let name = Cells::new(row).text()?;
                    Ok(Namespace {
                        is_default: name == "main",
                        name,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            namespaces.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(namespaces)
        })
    }

    fn relations<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Relation>>> {
        Box::pin(async move {
            if !exists(session, namespace).await? {
                return Ok(Vec::new());
            }
            let sql = format!(
                "select name, type from {}.sqlite_schema \
                 where type in ('table', 'view') and name not like 'sqlite\\_%' escape '\\'",
                schema(namespace)
            );
            let mut relations = read_rows(session, &sql)
                .await?
                .into_iter()
                .map(|row| {
                    let mut cells = Cells::new(row);
                    let name = cells.text()?;
                    let kind = kind(&cells.text()?);
                    Ok(Relation {
                        name,
                        kind,
                        comment: None,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            relations.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(relations)
        })
    }

    fn columns<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relations: &'a [&'a str],
    ) -> BoxFuture<'a, Result<BTreeMap<String, Vec<ColumnInfo>>>> {
        Box::pin(async move {
            if relations.is_empty() || !exists(session, namespace).await? {
                return Ok(BTreeMap::new());
            }
            let columns = match read_columns(session, namespace, relations).await {
                Ok(columns) => columns,
                // A view over a dropped table fails the whole read: read one relation at a time
                // and leave out the ones that fail.
                Err(Error::Database(_)) if relations.len() > 1 => {
                    let mut columns = BTreeMap::new();
                    for relation in relations {
                        match read_columns(session, namespace, &[relation]).await {
                            Ok(one) => columns.extend(one),
                            Err(Error::Database(_)) => {}
                            Err(error) => return Err(error),
                        }
                    }
                    columns
                }
                Err(error) => return Err(error),
            };
            Ok(columns
                .into_iter()
                .map(|(relation, columns)| {
                    (relation, columns.into_iter().map(|c| c.info).collect())
                })
                .collect())
        })
    }

    fn details<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<RelationDetails>>> {
        Box::pin(async move {
            if !exists(session, namespace).await? {
                return Ok(None);
            }
            let Some((kind, sql)) = entry(session, namespace, relation).await? else {
                return Ok(None);
            };
            let raw = read_columns(session, namespace, &[relation])
                .await?
                .remove(relation)
                .unwrap_or_default();
            if kind == RelationKind::View {
                return Ok(Some(RelationDetails {
                    columns: raw.into_iter().map(|c| c.info).collect(),
                    ..RelationDetails::default()
                }));
            }
            let indexes = read_indexes(session, namespace, relation).await?;
            let foreign = read_foreign_keys(session, namespace, relation).await?;
            let parsed = sql
                .as_deref()
                .map(schema_sql::table_constraints)
                .unwrap_or_default();

            let mut keys = Vec::new();
            let mut primary: Vec<&RawColumn> = raw.iter().filter(|c| c.pk > 0).collect();
            primary.sort_by_key(|c| c.pk);
            if !primary.is_empty() {
                keys.push(KeyInfo {
                    name: parsed.primary.and_then(|p| p.name),
                    kind: KeyKind::Primary,
                    columns: primary.iter().map(|c| c.info.name.clone()).collect(),
                });
            }
            let mut unique = parsed.unique;
            for (index, origin) in &indexes {
                if origin == "u" {
                    keys.push(KeyInfo {
                        name: take(&mut unique, &index.columns).and_then(|c| c.name),
                        kind: KeyKind::Unique,
                        columns: index.columns.clone(),
                    });
                }
            }
            let mut named_foreign = parsed.foreign;
            for key in foreign {
                let declared = take(&mut named_foreign, &key.columns);
                keys.push(KeyInfo {
                    name: declared.as_ref().and_then(|c| c.name.clone()),
                    kind: KeyKind::Foreign {
                        namespace: namespace.to_owned(),
                        relation: key.target,
                        columns: key.target_columns,
                        on_delete: key.on_delete,
                        on_update: key.on_update,
                        deferrable: declared.and_then(|c| c.deferrable),
                        enforced: None,
                        validated: None,
                    },
                    columns: key.columns,
                });
            }
            for check in parsed.checks {
                keys.push(KeyInfo {
                    name: check.name,
                    kind: KeyKind::Check {
                        expression: check.expression,
                        enforced: None,
                        validated: None,
                    },
                    columns: check.columns,
                });
            }
            keys.sort_by(|a, b| {
                rank(&a.kind)
                    .cmp(&rank(&b.kind))
                    .then_with(|| (a.name.is_none(), &a.name).cmp(&(b.name.is_none(), &b.name)))
            });
            Ok(Some(RelationDetails {
                columns: raw.into_iter().map(|c| c.info).collect(),
                indexes: indexes.into_iter().map(|(index, _)| index).collect(),
                keys,
            }))
        })
    }

    /// The relation's own `CREATE`, then those of its indexes and triggers, as SQLite keeps them.
    fn ddl<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            if !exists(session, namespace).await? {
                return Ok(None);
            }
            // A trigger keeps the table name as its `CREATE` wrote it; SQLite matches names
            // without ASCII case, as `nocase` does.
            let sql = format!(
                "select type, name, sql from {}.sqlite_schema \
                 where sql is not null \
                   and (type in ('table', 'view') and name = {relation} \
                     or type in ('index', 'trigger') and tbl_name = {relation} collate nocase)",
                schema(namespace),
                relation = literal(relation),
            );
            let mut parts = Vec::new();
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                let order = match cells.text()?.as_str() {
                    "table" | "view" => 0,
                    "index" => 1,
                    _ => 2,
                };
                parts.push((order, cells.text()?, cells.text()?));
            }
            if !parts.iter().any(|(order, ..)| *order == 0) {
                return Ok(None);
            }
            parts.sort();
            let statements: Vec<String> = parts
                .into_iter()
                .map(|(_, _, sql)| format!("{sql};\n"))
                .collect();
            Ok(Some(statements.join("\n")))
        })
    }

    /// The statements as SQLite keeps them, always as `CREATE TABLE ` and the name without its
    /// schema. Foreign keys stay inside: SQLite adds none later.
    fn create_table<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
        into: &'a str,
    ) -> BoxFuture<'a, Result<Option<TableScript>>> {
        Box::pin(async move {
            if !exists(session, namespace).await? {
                return Ok(None);
            }
            let Some((RelationKind::Table, Some(sql))) =
                entry(session, namespace, relation).await?
            else {
                return Ok(None);
            };
            let put = |sql: &str, start: &str| {
                sql.strip_prefix(start)
                    .map(|rest| format!("{start}{}.{rest}", schema(into)))
            };
            let Some(table) = put(&sql, "CREATE TABLE ") else {
                return Err(Error::Unsupported(format!("copying {relation}: {VIRTUAL}")));
            };
            let columns = read_columns(session, namespace, &[relation])
                .await?
                .remove(relation)
                .unwrap_or_default();
            let indexes = format!(
                "select name, sql from {}.sqlite_schema \
                 where type = 'index' and sql is not null and tbl_name = {} collate nocase \
                 order by name",
                schema(namespace),
                literal(relation)
            );
            let mut after_rows = Vec::new();
            for row in read_rows(session, &indexes).await? {
                let mut cells = Cells::new(row);
                let name = cells.text()?;
                let sql = cells.text()?;
                after_rows.push(AfterRows {
                    kind: AfterRowsKind::Index,
                    name,
                    sql: put(&sql, "CREATE INDEX ")
                        .or_else(|| put(&sql, "CREATE UNIQUE INDEX "))
                        .ok_or_else(|| unexpected("a CREATE INDEX"))?,
                });
            }
            Ok(Some(TableScript {
                columns: columns.into_iter().map(|column| column.info).collect(),
                table: vec![table],
                after_rows,
                ..TableScript::default()
            }))
        })
    }

    fn table_facts<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
    ) -> BoxFuture<'a, Result<BTreeMap<String, TableFacts>>> {
        Box::pin(async move {
            let sql = format!(
                "select name, type from pragma_table_list \
                 where schema = {} and type in ('virtual', 'shadow')",
                literal(namespace)
            );
            read_rows(session, &sql)
                .await?
                .into_iter()
                .map(|row| {
                    let mut cells = Cells::new(row);
                    let name = cells.text()?;
                    let refused = match cells.text()?.as_str() {
                        "virtual" => VIRTUAL,
                        _ => "it belongs to a virtual table",
                    };
                    let facts = TableFacts {
                        refused: Some(refused.to_owned()),
                        ..TableFacts::default()
                    };
                    Ok((name, facts))
                })
                .collect()
        })
    }

    /// SQLite keeps no index of who points where: every table's keys are read and matched by the
    /// target's name, without ASCII case as SQLite matches it.
    fn references<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<Reference>>>> {
        Box::pin(async move {
            if !exists(session, namespace).await?
                || entry(session, namespace, relation).await?.is_none()
            {
                return Ok(None);
            }
            let sql = format!(
                "select m.name from {}.sqlite_schema m \
                 where m.type = 'table' and exists (select 1 \
                   from pragma_foreign_key_list(m.name, {}) f \
                   where f.\"table\" = {} collate nocase)",
                schema(namespace),
                literal(namespace),
                literal(relation),
            );
            let tables = read_rows(session, &sql)
                .await?
                .into_iter()
                .map(|row| Cells::new(row).text())
                .collect::<Result<Vec<_>>>()?;
            let mut references = Vec::new();
            for table in tables {
                let declared = entry(session, namespace, &table)
                    .await?
                    .and_then(|(_, sql)| sql)
                    .map(|sql| schema_sql::table_constraints(&sql).foreign)
                    .unwrap_or_default();
                let mut declared = declared;
                for key in read_foreign_keys(session, namespace, &table).await? {
                    let name = take(&mut declared, &key.columns).and_then(|c| c.name);
                    if key.target.eq_ignore_ascii_case(relation) {
                        references.push(Reference {
                            name,
                            namespace: namespace.to_owned(),
                            relation: table.clone(),
                            columns: key.columns,
                            referenced: key.target_columns,
                            on_delete: key.on_delete,
                            on_update: key.on_update,
                        });
                    }
                }
            }
            references.sort_by(|a, b| {
                (&a.relation, a.name.is_none(), &a.name).cmp(&(
                    &b.relation,
                    b.name.is_none(),
                    &b.name,
                ))
            });
            Ok(Some(references))
        })
    }

    fn triggers<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<TriggerInfo>>>> {
        Box::pin(async move {
            if !exists(session, namespace).await?
                || entry(session, namespace, relation).await?.is_none()
            {
                return Ok(None);
            }
            let sql = format!(
                "select name, sql from {}.sqlite_schema \
                 where type = 'trigger' and tbl_name = {} collate nocase",
                schema(namespace),
                literal(relation),
            );
            let mut triggers = Vec::new();
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                let name = cells.text()?;
                let definition = cells.optional_text()?;
                let (timing, events) = definition
                    .as_deref()
                    .and_then(schema_sql::trigger_head)
                    .ok_or_else(|| unexpected("a trigger SQLite can read"))?;
                triggers.push(TriggerInfo {
                    name,
                    timing,
                    events,
                    // SQLite has no statement triggers.
                    row_level: true,
                    enabled: true,
                    definition,
                    function: None,
                });
            }
            triggers.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(Some(triggers))
        })
    }

    fn properties<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<RelationProperties>>> {
        Box::pin(async move {
            if !exists(session, namespace).await? {
                return Ok(None);
            }
            let Some((kind, _)) = entry(session, namespace, relation).await? else {
                return Ok(None);
            };
            let mut properties = RelationProperties::default();
            if kind == RelationKind::View {
                return Ok(Some(properties));
            }
            properties.estimated_rows = estimated_rows(session, namespace, relation).await?;
            if let Some((data, index)) = sizes(session, namespace, relation).await? {
                properties.data_bytes = Some(data);
                properties.index_bytes = Some(index);
                properties.total_bytes = Some(data + index);
            }
            let sql = format!(
                "select wr, strict from pragma_table_list({}) where schema = {}",
                literal(relation),
                literal(namespace),
            );
            if let Some(row) = read_rows(session, &sql).await?.pop() {
                let mut cells = Cells::new(row);
                for label in ["Without rowid", "Strict"] {
                    if cells.bool()? {
                        properties.extra.push((label.to_owned(), "Yes".to_owned()));
                    }
                }
            }
            Ok(Some(properties))
        })
    }

    fn table_sizes<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
    ) -> BoxFuture<'a, Result<BTreeMap<String, TableSize>>> {
        Box::pin(async move {
            if !exists(session, namespace).await? {
                return Ok(BTreeMap::new());
            }
            // Joined in SQL, SQLite reads `dbstat` again for each row of `sqlite_schema` (about
            // 0.2 s for 1,000 tables); read once and joined here, it takes a few milliseconds.
            let sql = format!("select name, pgsize from dbstat({}, 1)", literal(namespace));
            let btrees = match read_rows(session, &sql).await {
                Ok(rows) => rows,
                Err(Error::Database(error)) if error.message.contains("dbstat") => {
                    return Ok(BTreeMap::new());
                }
                Err(error) => return Err(error),
            };
            let mut pages = HashMap::new();
            for row in btrees {
                let mut cells = Cells::new(row);
                let name = cells.text()?;
                let size = u64::try_from(cells.int()?).map_err(|_| unexpected("a size"))?;
                pages.insert(name, size);
            }
            // Every index counts, the automatic ones of keys (`sqlite_autoindex_…`) too.
            let sql = format!(
                "select type, name, tbl_name from {}.sqlite_schema \
                 where type = 'index' \
                   or type = 'table' and name not like 'sqlite\\_%' escape '\\'",
                schema(namespace)
            );
            let mut tables = Vec::new();
            let mut indexes = Vec::new();
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                let kind = cells.text()?;
                let name = cells.text()?;
                let table = cells.text()?;
                if kind == "table" {
                    tables.push(name);
                } else {
                    indexes.push((name, table));
                }
            }
            let mut sizes = BTreeMap::new();
            for table in tables {
                let data_bytes = pages.get(&table).copied().unwrap_or(0);
                // `tbl_name` keeps the name as the `CREATE INDEX` wrote it, so case may differ.
                let index_bytes = indexes
                    .iter()
                    .filter(|(_, of)| of.eq_ignore_ascii_case(&table))
                    .map(|(index, _)| pages.get(index).copied().unwrap_or(0))
                    .sum();
                let size = TableSize {
                    total_bytes: data_bytes + index_bytes,
                    data_bytes,
                    index_bytes,
                };
                sizes.insert(table, size);
            }
            Ok(sizes)
        })
    }
}

/// The row count `ANALYZE` left in `sqlite_stat1`: the first number of each of the table's rows.
async fn estimated_rows(
    session: &mut dyn Session,
    namespace: &str,
    relation: &str,
) -> Result<Option<u64>> {
    let sql = format!(
        "select 1 from {}.sqlite_schema where type = 'table' and name = 'sqlite_stat1'",
        schema(namespace)
    );
    if read_rows(session, &sql).await?.is_empty() {
        return Ok(None);
    }
    let sql = format!(
        "select stat from {}.sqlite_stat1 where tbl = {}",
        schema(namespace),
        literal(relation)
    );
    let mut rows = None;
    for row in read_rows(session, &sql).await? {
        let stat = Cells::new(row).optional_text()?.unwrap_or_default();
        if let Some(count) = stat.split(' ').next().and_then(|n| n.parse::<u64>().ok()) {
            rows = Some(rows.map_or(count, |rows: u64| rows.max(count)));
        }
    }
    Ok(rows)
}

/// Bytes of the table's own b-tree and of its indexes, from the `dbstat` table, or `None` when
/// SQLite was built without it.
async fn sizes(
    session: &mut dyn Session,
    namespace: &str,
    relation: &str,
) -> Result<Option<(u64, u64)>> {
    let sql = format!(
        "select coalesce(sum(case when d.name = {rel} then d.pgsize end), 0), \
           coalesce(sum(case when d.name <> {rel} then d.pgsize end), 0) \
         from dbstat({ns}, 1) d \
         where d.name = {rel} or d.name in (select name from {schema}.sqlite_schema \
           where type = 'index' and tbl_name = {rel} collate nocase)",
        rel = literal(relation),
        ns = literal(namespace),
        schema = schema(namespace),
    );
    match read_rows(session, &sql).await {
        Ok(mut rows) => {
            let Some(row) = rows.pop() else {
                return Ok(None);
            };
            let mut cells = Cells::new(row);
            let data = u64::try_from(cells.int()?).map_err(|_| unexpected("a size"))?;
            let index = u64::try_from(cells.int()?).map_err(|_| unexpected("a size"))?;
            Ok(Some((data, index)))
        }
        Err(Error::Database(error)) if error.message.contains("dbstat") => Ok(None),
        Err(error) => Err(error),
    }
}

struct RawColumn {
    info: ColumnInfo,
    /// Position in the primary key from 1; 0 outside it.
    pk: i64,
}

fn literal(text: &str) -> String {
    qd_sql::quote_literal(text, DbKind::Sqlite)
}

fn schema(namespace: &str) -> String {
    format!("\"{}\"", namespace.replace('"', "\"\""))
}

fn kind(text: &str) -> RelationKind {
    match text {
        "view" => RelationKind::View,
        _ => RelationKind::Table,
    }
}

async fn exists(session: &mut dyn Session, namespace: &str) -> Result<bool> {
    let sql = format!(
        "select name from pragma_database_list where name = {}",
        literal(namespace)
    );
    Ok(!read_rows(session, &sql).await?.is_empty())
}

/// The kind and `CREATE` text of a table or view.
async fn entry(
    session: &mut dyn Session,
    namespace: &str,
    relation: &str,
) -> Result<Option<(RelationKind, Option<String>)>> {
    let sql = format!(
        "select type, sql from {}.sqlite_schema where type in ('table', 'view') and name = {}",
        schema(namespace),
        literal(relation)
    );
    let Some(row) = read_rows(session, &sql).await?.into_iter().next() else {
        return Ok(None);
    };
    let mut cells = Cells::new(row);
    Ok(Some((kind(&cells.text()?), cells.optional_text()?)))
}

async fn read_columns(
    session: &mut dyn Session,
    namespace: &str,
    relations: &[&str],
) -> Result<BTreeMap<String, Vec<RawColumn>>> {
    let names: Vec<String> = relations.iter().map(|name| literal(name)).collect();
    let sql = format!(
        "select m.name, m.type = 'table', m.sql, c.name, c.type, c.\"notnull\", c.dflt_value, \
           c.pk, c.hidden \
         from {}.sqlite_schema m join pragma_table_xinfo(m.name, {}) c \
         where m.type in ('table', 'view') and m.name in ({}) \
         order by m.name, c.cid",
        schema(namespace),
        literal(namespace),
        names.join(", ")
    );
    let mut out: BTreeMap<String, Vec<RawColumn>> = BTreeMap::new();
    let mut declared: HashMap<String, TableColumns> = HashMap::new();
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        let relation = cells.text()?;
        let table = cells.bool()?;
        let create = cells.optional_text()?;
        let name = cells.text()?;
        let type_name = cells.optional_text()?.unwrap_or_default();
        let not_null = cells.bool()?;
        let default = cells.optional_text()?;
        let pk = cells.int()?;
        // 1: a virtual table's hidden column; 2, 3: generated, virtual or stored.
        let hidden = cells.int()?;
        if hidden == 1 {
            continue;
        }
        let clauses = declared.entry(relation.clone()).or_insert_with(|| {
            create
                .as_deref()
                .filter(|_| table)
                .map(schema_sql::table_columns)
                .unwrap_or_default()
        });
        let clause = clauses
            .columns
            .iter()
            .find(|clause| clause.name.eq_ignore_ascii_case(&name));
        let generated = (hidden >= 2).then(|| Generated {
            expression: clause.and_then(|c| c.generated.clone()),
            stored: hidden == 3,
        });
        let auto = clause
            .is_some_and(|c| c.autoincrement)
            .then_some(AutoKind::AutoIncrement);
        out.entry(relation).or_default().push(RawColumn {
            info: ColumnInfo {
                name,
                type_name,
                nullable: !not_null,
                default: default.filter(|_| hidden == 0),
                comment: None,
                primary_key: pk > 0,
                auto,
                generated,
                collation: clause.and_then(|c| c.collation.clone()),
                ..ColumnInfo::default()
            },
            pk,
        });
    }
    for (relation, columns) in &mut out {
        // The one `INTEGER PRIMARY KEY` of a rowid table is the rowid, never null. A primary key
        // of a `WITHOUT ROWID` table is reported `notnull` already.
        let rowid_table = declared
            .get(relation)
            .is_some_and(|table| !table.columns.is_empty() && !table.without_rowid);
        let mut key = columns.iter_mut().filter(|c| c.pk > 0);
        if let (Some(only), None) = (key.next(), key.next())
            && only.info.type_name.eq_ignore_ascii_case("INTEGER")
        {
            only.info.nullable = false;
            if rowid_table && only.info.auto.is_none() {
                only.info.auto = Some(AutoKind::RowId);
            }
        }
    }
    Ok(out)
}

/// Indexes, primary first, then by name, each with its origin: `pk`, `u` (unique constraint),
/// `c` (`CREATE INDEX`).
async fn read_indexes(
    session: &mut dyn Session,
    namespace: &str,
    relation: &str,
) -> Result<Vec<(IndexInfo, String)>> {
    let ns = literal(namespace);
    let sql = format!(
        "select i.name, i.\"unique\", i.origin, x.cid, x.name, s.sql, x.\"desc\", i.partial \
         from pragma_index_list({}, {ns}) i \
         join pragma_index_xinfo(i.name, {ns}) x \
         left join {}.sqlite_schema s on s.type = 'index' and s.name = i.name \
         where x.key = 1 \
         order by i.name, x.seqno",
        literal(relation),
        schema(namespace),
    );
    let mut indexes: Vec<(IndexInfo, String)> = Vec::new();
    let mut terms: Option<Vec<String>> = None;
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        let name = cells.text()?;
        let unique = cells.bool()?;
        let origin = cells.text()?;
        let cid = cells.int()?;
        let column = cells.optional_text()?;
        let sql = cells.optional_text()?;
        let descending = cells.bool()?;
        let partial = cells.bool()?;
        if indexes.last().is_none_or(|(index, _)| index.name != name) {
            terms = None;
            let predicate = sql
                .as_deref()
                .filter(|_| partial)
                .and_then(schema_sql::index_predicate);
            indexes.push((
                IndexInfo {
                    primary: origin == "pk",
                    name,
                    columns: Vec::new(),
                    unique,
                    method: None,
                    descending: Vec::new(),
                    include: Vec::new(),
                    predicate,
                    usable: true,
                },
                origin,
            ));
        }
        let (index, _) = indexes.last_mut().expect("pushed above");
        index.descending.push(descending);
        let column = match cid {
            -2 => {
                let terms = terms.get_or_insert_with(|| {
                    sql.as_deref()
                        .map(schema_sql::index_terms)
                        .unwrap_or_default()
                });
                terms
                    .get(index.columns.len())
                    .cloned()
                    .unwrap_or_else(|| "(expression)".to_owned())
            }
            -1 => "rowid".to_owned(),
            _ => column.unwrap_or_default(),
        };
        index.columns.push(column);
    }
    indexes.sort_by(|(a, _), (b, _)| b.primary.cmp(&a.primary).then_with(|| a.name.cmp(&b.name)));
    Ok(indexes)
}

struct ForeignKey {
    columns: Vec<String>,
    target: String,
    target_columns: Vec<String>,
    on_delete: Option<FkAction>,
    on_update: Option<FkAction>,
}

/// Foreign keys in the order the `CREATE` declares them. A reference without columns names the
/// target's primary key.
async fn read_foreign_keys(
    session: &mut dyn Session,
    namespace: &str,
    relation: &str,
) -> Result<Vec<ForeignKey>> {
    let ns = literal(namespace);
    let sql = format!(
        "select id, \"table\", \"from\", \"to\", on_delete, on_update \
         from pragma_foreign_key_list({}, {ns}) \
         order by id desc, seq",
        literal(relation)
    );
    let mut keys: Vec<(i64, ForeignKey, bool)> = Vec::new();
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        let id = cells.int()?;
        let target = cells.text()?;
        let from = cells.text()?;
        let to = cells.optional_text()?;
        let on_delete = action(&cells.text()?);
        let on_update = action(&cells.text()?);
        if keys.last().is_none_or(|(last, ..)| *last != id) {
            let key = ForeignKey {
                columns: Vec::new(),
                target,
                target_columns: Vec::new(),
                on_delete,
                on_update,
            };
            keys.push((id, key, false));
        }
        let (_, key, implicit) = keys.last_mut().expect("pushed above");
        key.columns.push(from);
        match to {
            Some(to) => key.target_columns.push(to),
            None => *implicit = true,
        }
    }
    let mut out = Vec::new();
    for (_, mut key, implicit) in keys {
        if implicit {
            let sql = format!(
                "select name from pragma_table_info({}, {ns}) where pk > 0 order by pk",
                literal(&key.target)
            );
            key.target_columns = read_rows(session, &sql)
                .await?
                .into_iter()
                .map(|row| Cells::new(row).text())
                .collect::<Result<Vec<_>>>()?;
        }
        out.push(key);
    }
    Ok(out)
}

/// `pragma_foreign_key_list`'s words for an action.
fn action(rule: &str) -> Option<FkAction> {
    Some(match rule {
        "NO ACTION" => FkAction::NoAction,
        "RESTRICT" => FkAction::Restrict,
        "CASCADE" => FkAction::Cascade,
        "SET NULL" => FkAction::SetNull,
        "SET DEFAULT" => FkAction::SetDefault,
        _ => return None,
    })
}

/// The first constraint read from the `CREATE` text on the same columns; SQLite matches column
/// names without ASCII case.
fn take(constraints: &mut Vec<Constraint>, columns: &[String]) -> Option<Constraint> {
    let same = |constraint: &Constraint| {
        constraint.columns.len() == columns.len()
            && constraint
                .columns
                .iter()
                .zip(columns)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
    };
    let at = constraints.iter().position(same)?;
    Some(constraints.remove(at))
}

fn rank(kind: &KeyKind) -> u8 {
    match kind {
        KeyKind::Primary => 0,
        KeyKind::Unique => 1,
        KeyKind::Foreign { .. } => 2,
        KeyKind::Check { .. } => 3,
    }
}
