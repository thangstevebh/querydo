//! The table again in another schema. The server leaves the schema out of a name its search path
//! finds, so the source is read with a path of its own schema only and the statements run with a
//! path that starts at the new one: no name is ever replaced inside text.

use std::collections::BTreeMap;

use qd_core::{RelationKind, Result};
use qd_driver::{
    AfterRows, AfterRowsKind, Cells, KeyScript, KeyTarget, Loses, Session, SharedObject,
    TableFacts, TableScript, read_rows,
};

use crate::introspect::{
    ColumnRow, column_line, comments, literal, major, namespace_oid, read_columns,
    read_constraints, read_head, read_indexes,
};

pub(crate) async fn create_table(
    session: &mut dyn Session,
    namespace: &str,
    relation: &str,
    into: &str,
) -> Result<Option<TableScript>> {
    read_rows(session, &search_path(&[namespace])).await?;
    let script = script(session, namespace, relation, into).await;
    let back = read_rows(session, "reset search_path").await;
    let script = script?;
    back?;
    Ok(script)
}

fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A path the server looks names up in, after its own `pg_catalog`.
fn search_path(namespaces: &[&str]) -> String {
    let names: Vec<String> = namespaces.iter().map(|name| ident(name)).collect();
    format!("set search_path to {}", names.join(", "))
}

async fn script(
    session: &mut dyn Session,
    namespace: &str,
    relation: &str,
    into: &str,
) -> Result<Option<TableScript>> {
    let Some(head) = read_head(session, namespace, relation).await? else {
        return Ok(None);
    };
    if head.kind != RelationKind::Table {
        return Ok(None);
    }
    let table = format!("{}.{}", ident(into), ident(relation));
    let columns = read_columns(session, &format!("c.oid = {}", head.oid)).await?;
    let sequences = read_sequences(session, head.oid, namespace).await?;
    let mut shared = read_types(session, head.oid, namespace, into).await?;
    let mut script = TableScript {
        columns: columns.iter().map(ColumnRow::info).collect(),
        settings: vec![if into == "public" {
            search_path(&[into])
        } else {
            search_path(&[into, "public"])
        }],
        ..TableScript::default()
    };

    let mut identities = BTreeMap::new();
    let mut owned = Vec::new();
    for sequence in sequences {
        let name = format!("{}.{}", ident(into), ident(&sequence.name));
        match sequence.owner {
            Owner::Identity(column) => {
                identities.insert(column, sequence.options);
            }
            Owner::Column(column) => {
                script.table.push(format!(
                    "create sequence {name} as {} {}",
                    sequence.type_name, sequence.options
                ));
                owned.push(format!(
                    "alter sequence {name} owned by {table}.{}",
                    ident(&column)
                ));
            }
            Owner::None => shared.push(SharedObject {
                exists: format!(
                    "select 1 from pg_catalog.pg_class \
                     where relnamespace = {} and relname = {}",
                    namespace_oid(into),
                    literal(&sequence.name)
                ),
                create: format!(
                    "create sequence {name} as {} {}",
                    sequence.type_name, sequence.options
                ),
            }),
        }
    }
    script.shared = shared;

    let mut lines: Vec<String> = columns
        .iter()
        .map(|column| column_line(column, identities.get(&column.name).map(String::as_str)))
        .collect();
    let major = major(session);
    for constraint in read_constraints(session, head.oid, major).await? {
        match constraint.contype.as_str() {
            "f" => {}
            // `CREATE TABLE` would hold every row to it.
            "c" if !constraint.validated => script.after_rows.push(AfterRows {
                kind: AfterRowsKind::Check,
                name: constraint.name,
                sql: format!("alter table {table} add {}", constraint.definition),
            }),
            _ => lines.push(constraint.definition),
        }
    }
    script.foreign_keys = read_keys(session, &format!("con.conrelid = {}", head.oid))
        .await?
        .into_iter()
        .map(|(_, key, definition)| {
            let namespace = if key.namespace == namespace {
                into.to_owned()
            } else {
                key.namespace
            };
            KeyScript {
                // Not `public` too: a table of the same name there is not the one it means.
                sql: vec![
                    search_path(&[into]),
                    format!("alter table {table} add {definition}"),
                ],
                name: key.name,
                namespace,
                relation: key.relation,
            }
        })
        .collect();
    let unlogged = if head.unlogged { "unlogged " } else { "" };
    script.table.push(format!(
        "create {unlogged}table {table} (\n    {}\n)",
        lines.join(",\n    ")
    ));
    script.table.extend(owned);
    script
        .table
        .extend(comments("table", &table, head.comment.as_deref(), &columns));
    for index in read_indexes(session, head.oid).await? {
        if !index.from_constraint {
            script.after_rows.push(AfterRows {
                kind: AfterRowsKind::Index,
                name: index.info.name,
                sql: index.definition_in_path,
            });
        }
    }
    Ok(Some(script))
}

enum Owner {
    None,
    /// The column is `GENERATED … AS IDENTITY`, which makes the sequence.
    Identity(String),
    /// `serial`, or `OWNED BY`.
    Column(String),
}

struct Sequence {
    name: String,
    type_name: String,
    options: String,
    owner: Owner,
}

/// The sequences that belong to the table's columns, and those of the same schema that a default
/// asks. One of another schema is named with it and stays there.
async fn read_sequences(
    session: &mut dyn Session,
    oid: i64,
    namespace: &str,
) -> Result<Vec<Sequence>> {
    let sql = format!(
        "select s.relname::text, pg_catalog.format_type(q.seqtypid, null), \
           pg_catalog.format('increment by %s minvalue %s maxvalue %s start with %s cache %s %s', \
             q.seqincrement, q.seqmin, q.seqmax, q.seqstart, q.seqcache, \
             case when q.seqcycle then 'cycle' else 'no cycle' end), \
           x.deptype, a.attname::text \
         from ( \
             select d.objid as oid, d.deptype::text as deptype, d.refobjsubid as attnum \
             from pg_catalog.pg_depend d \
             where d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass \
               and d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass \
               and d.refobjid = {oid} and d.refobjsubid > 0 and d.deptype in ('a', 'i') \
             union all \
             select distinct d.refobjid, null, null::pg_catalog.int4 \
             from pg_catalog.pg_attrdef ad \
             join pg_catalog.pg_depend d on d.objid = ad.oid \
               and d.classid = 'pg_catalog.pg_attrdef'::pg_catalog.regclass \
               and d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass \
             where ad.adrelid = {oid} and not exists ( \
               select 1 from pg_catalog.pg_depend o \
               where o.classid = 'pg_catalog.pg_class'::pg_catalog.regclass \
                 and o.objid = d.refobjid and o.refobjid = {oid} \
                 and o.deptype in ('a', 'i')) \
           ) x \
         join pg_catalog.pg_class s on s.oid = x.oid and s.relkind = 'S' \
         join pg_catalog.pg_sequence q on q.seqrelid = s.oid \
         left join pg_catalog.pg_attribute a on a.attrelid = {oid} and a.attnum = x.attnum \
         where s.relnamespace = {} \
         order by s.relname",
        namespace_oid(namespace)
    );
    read_rows(session, &sql)
        .await?
        .into_iter()
        .map(|row| {
            let mut cells = Cells::new(row);
            let name = cells.text()?;
            let type_name = cells.text()?;
            let options = cells.text()?;
            let owner = match (cells.optional_text()?.as_deref(), cells.optional_text()?) {
                (Some("i"), Some(column)) => Owner::Identity(column),
                (Some(_), Some(column)) => Owner::Column(column),
                _ => Owner::None,
            };
            Ok(Sequence {
                name,
                type_name,
                options,
                owner,
            })
        })
        .collect()
}

/// The enums, domains, composite and range types of the same schema that the columns use, the
/// ones others are made of first. An extension makes its own types.
async fn read_types(
    session: &mut dyn Session,
    oid: i64,
    namespace: &str,
    into: &str,
) -> Result<Vec<SharedObject>> {
    let schema = namespace_oid(namespace);
    let multirange = major(session) >= 14;
    let (of_multirange, multirange_name) = if multirange {
        (
            "union all select r.rngtypid from pg_catalog.pg_range r where r.rngmultitypid = t.oid ",
            "(select ', multirange_type_name = ' || pg_catalog.quote_ident(m.typname) \
              from pg_catalog.pg_type m where m.oid = r.rngmultitypid)",
        )
    } else {
        ("", "''")
    };
    let collation = |collation: &str, type_collation: &str| {
        format!(
            "case when {collation} <> 0 and {collation} <> {type_collation} then \
               (select ' collate ' || pg_catalog.quote_ident(cn.nspname) || '.' \
                  || pg_catalog.quote_ident(co.collname) \
                from pg_catalog.pg_collation co \
                join pg_catalog.pg_namespace cn on cn.oid = co.collnamespace \
                where co.oid = {collation}) else '' end"
        )
    };
    let sql = format!(
        "with recursive used(oid, depth) as ( \
           select a.atttypid, 0 from pg_catalog.pg_attribute a \
           where a.attrelid = {oid} and a.attnum > 0 and not a.attisdropped \
           union all \
           select part.oid, used.depth + 1 from used \
           join pg_catalog.pg_type t on t.oid = used.oid and t.typnamespace = {schema} \
           cross join lateral ( \
             select t.typelem as oid where t.typelem <> 0 and t.typcategory = 'A' \
             union all select t.typbasetype where t.typbasetype <> 0 \
             union all select r.rngsubtype from pg_catalog.pg_range r where r.rngtypid = t.oid \
             {of_multirange}\
             union all select a.atttypid from pg_catalog.pg_attribute a \
               where t.typtype = 'c' and a.attrelid = t.typrelid and a.attnum > 0 \
                 and not a.attisdropped \
           ) part \
         ) \
         select t.typname::text, case t.typtype \
           when 'e' then 'enum (' || coalesce((select pg_catalog.string_agg( \
               pg_catalog.quote_literal(e.enumlabel), ', ' order by e.enumsortorder) \
             from pg_catalog.pg_enum e where e.enumtypid = t.oid), '') || ')' \
           when 'd' then pg_catalog.format_type(t.typbasetype, t.typtypmod) \
             || {domain_collation} \
             || coalesce(' default ' || pg_catalog.pg_get_expr(t.typdefaultbin, 0), '') \
             || case when t.typnotnull then ' not null' else '' end \
             || coalesce((select pg_catalog.string_agg(' constraint ' \
                 || pg_catalog.quote_ident(con.conname) || ' ' \
                 || pg_catalog.pg_get_constraintdef(con.oid), '' order by con.conname) \
               from pg_catalog.pg_constraint con \
               where con.contypid = t.oid and con.contype = 'c'), '') \
           when 'c' then '(' || coalesce((select pg_catalog.string_agg( \
               pg_catalog.quote_ident(a.attname) || ' ' \
                 || pg_catalog.format_type(a.atttypid, a.atttypmod) || {field_collation}, \
               ', ' order by a.attnum) \
             from pg_catalog.pg_attribute a \
             join pg_catalog.pg_type ft on ft.oid = a.atttypid \
             where a.attrelid = t.typrelid and a.attnum > 0 and not a.attisdropped), '') || ')' \
           when 'r' then (select 'range (subtype = ' \
               || pg_catalog.format_type(r.rngsubtype, null) \
               || ', subtype_opclass = ' || pg_catalog.quote_ident(opn.nspname) || '.' \
               || pg_catalog.quote_ident(op.opcname) \
               || case when r.rngsubdiff::pg_catalog.oid <> 0 \
                 then ', subtype_diff = ' || r.rngsubdiff::pg_catalog.text else '' end \
               || coalesce({multirange_name}, '') || ')' \
             from pg_catalog.pg_range r \
             join pg_catalog.pg_opclass op on op.oid = r.rngsubopc \
             join pg_catalog.pg_namespace opn on opn.oid = op.opcnamespace \
             where r.rngtypid = t.oid) \
           end, t.typtype::text \
         from (select oid, max(depth) as depth from used group by oid) u \
         join pg_catalog.pg_type t on t.oid = u.oid \
         left join pg_catalog.pg_type b on b.oid = t.typbasetype \
         left join pg_catalog.pg_class tc on tc.oid = t.typrelid \
         where t.typnamespace = {schema} \
           and (t.typtype in ('e', 'd', 'r') or t.typtype = 'c' and tc.relkind = 'c') \
           and not exists (select 1 from pg_catalog.pg_depend d \
             where d.classid = 'pg_catalog.pg_type'::pg_catalog.regclass and d.objid = t.oid \
               and d.deptype = 'e') \
         order by u.depth desc, t.typname",
        domain_collation = collation("t.typcollation", "b.typcollation"),
        field_collation = collation("a.attcollation", "ft.typcollation"),
    );
    read_rows(session, &sql)
        .await?
        .into_iter()
        .map(|row| {
            let mut cells = Cells::new(row);
            let name = cells.text()?;
            let definition = cells.text()?;
            let what = match cells.text()?.as_str() {
                "d" => "domain",
                _ => "type",
            };
            Ok(SharedObject {
                exists: format!(
                    "select 1 from pg_catalog.pg_type \
                     where typnamespace = {} and typname = {}",
                    namespace_oid(into),
                    literal(&name)
                ),
                create: format!(
                    "create {what} {}.{} as {definition}",
                    ident(into),
                    ident(&name)
                ),
            })
        })
        .collect()
}

/// Foreign keys as the table each is on, what it points at, and `CONSTRAINT name …`.
async fn read_keys(
    session: &mut dyn Session,
    filter: &str,
) -> Result<Vec<(String, KeyTarget, String)>> {
    // A key on a partitioned table repeats on each partition, with a parent.
    let sql = format!(
        "select c.relname::text, con.conname::text, fn.nspname::text, fc.relname::text, \
           'constraint ' || pg_catalog.quote_ident(con.conname) || ' ' \
             || pg_catalog.pg_get_constraintdef(con.oid, true) \
         from pg_catalog.pg_constraint con \
         join pg_catalog.pg_class c on c.oid = con.conrelid \
         join pg_catalog.pg_class fc on fc.oid = con.confrelid \
         join pg_catalog.pg_namespace fn on fn.oid = fc.relnamespace \
         where {filter} and con.contype = 'f' and con.conparentid = 0 \
         order by c.relname, con.conname"
    );
    read_rows(session, &sql)
        .await?
        .into_iter()
        .map(|row| {
            let mut cells = Cells::new(row);
            Ok((
                cells.text()?,
                KeyTarget {
                    name: cells.text()?,
                    namespace: cells.text()?,
                    relation: cells.text()?,
                },
                cells.text()?,
            ))
        })
        .collect()
}

pub(crate) async fn table_facts(
    session: &mut dyn Session,
    namespace: &str,
) -> Result<BTreeMap<String, TableFacts>> {
    let mut facts: BTreeMap<String, TableFacts> = BTreeMap::new();
    let schema = namespace_oid(namespace);
    let filter = format!("c.relnamespace = {schema} and not c.relispartition");
    for (relation, key, _) in read_keys(session, &filter).await? {
        facts.entry(relation).or_default().foreign_keys.push(key);
    }
    let sql = format!(
        "select relname::text from pg_catalog.pg_class \
         where relnamespace = {schema} and relkind = 'p' and not relispartition"
    );
    for row in read_rows(session, &sql).await? {
        let relation = Cells::new(row).text()?;
        facts.entry(relation).or_default().loses = Some(Loses::Partitions);
    }
    Ok(facts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_names_schemas_in_quotes() {
        assert_eq!(
            search_path(&["my \"app\"", "public"]),
            "set search_path to \"my \"\"app\"\"\", \"public\""
        );
    }
}
