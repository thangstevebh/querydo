//! Metadata from the `sys` catalog views of the session's database, read with the session's own
//! statements. Names reach the server as `N'…'` literals from `qd_sql::quote_literal`.
//!
//! The catalog compares names in the database's collation, which ignores case by default, so
//! every row is checked against the exact name asked for.

use std::collections::{BTreeMap, BTreeSet};

use qd_core::{
    AutoKind, ColumnInfo, DbKind, Error, FkAction, Generated, IndexInfo, KeyInfo, KeyKind,
    MetadataLimit, Namespace, Reference, Relation, RelationColumn, RelationDetails, RelationKind,
    RelationProperties, Result, TableSize, TriggerEvent, TriggerInfo, TriggerTiming,
};
use qd_driver::{
    BoxFuture, Cells, Introspector, Session, TableFacts, TableScript, read_rows, unexpected,
};

use crate::create;

pub(crate) struct SqlServerIntrospector;

/// Schemas of fixed database roles (`db_owner` …) have ids from 16384.
const NAMESPACES: &str = "select s.name, \
       cast(case when s.name = schema_name() then 1 else 0 end as bit) \
     from sys.schemas s \
     where s.schema_id < 16384 and s.name not in (N'sys', N'INFORMATION_SCHEMA', N'guest')";

impl Introspector for SqlServerIntrospector {
    fn namespaces<'a>(
        &'a self,
        session: &'a mut dyn Session,
    ) -> BoxFuture<'a, Result<Vec<Namespace>>> {
        Box::pin(async move {
            let mut namespaces = read_rows(session, NAMESPACES)
                .await?
                .into_iter()
                .map(|row| {
                    let mut cells = Cells::new(row);
                    Ok(Namespace {
                        name: cells.text()?,
                        is_default: cells.bool()?,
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
            let sql = format!(
                "select s.name, o.name, cast(case when o.type = 'V' then 1 else 0 end as bit), \
                   cast(p.value as nvarchar(max)) \
                 from sys.objects o \
                 join sys.schemas s on s.schema_id = o.schema_id \
                 left join sys.extended_properties p on p.class = 1 \
                   and p.major_id = o.object_id and p.minor_id = 0 \
                   and p.name = N'MS_Description' \
                 where s.name = {} and o.type in ('U', 'V') and o.is_ms_shipped = 0",
                literal(namespace)
            );
            let mut relations = Vec::new();
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                if cells.text()? != namespace {
                    continue;
                }
                let name = cells.text()?;
                let kind = if cells.bool()? {
                    RelationKind::View
                } else {
                    RelationKind::Table
                };
                let comment = cells.optional_text()?.filter(|c| !c.is_empty());
                relations.push(Relation {
                    name,
                    kind,
                    comment,
                });
            }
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
            if relations.is_empty() {
                return Ok(BTreeMap::new());
            }
            let wanted: BTreeSet<&str> = relations.iter().copied().collect();
            let names: Vec<String> = wanted.iter().map(|name| literal(name)).collect();
            let filter = format!(
                "s.name = {} and o.name in ({})",
                literal(namespace),
                names.join(", ")
            );
            let mut out: BTreeMap<String, Vec<ColumnInfo>> = BTreeMap::new();
            for (relation, column) in read_columns(session, &filter).await? {
                if relation.0 == namespace && wanted.contains(relation.1.as_str()) {
                    out.entry(relation.1).or_default().push(column);
                }
            }
            Ok(out)
        })
    }

    fn details<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<RelationDetails>>> {
        Box::pin(async move {
            let Some((id, _)) = find(session, namespace, relation).await? else {
                return Ok(None);
            };
            let columns = read_columns(session, &format!("o.object_id = {id}"))
                .await?
                .into_iter()
                .map(|(_, column)| column)
                .collect();
            let indexes = read_indexes(session, id).await?;
            let mut keys = read_unique_keys(session, id).await?;
            keys.extend(read_foreign_keys(session, id).await?);
            keys.extend(read_checks(session, id).await?);
            keys.sort_by(|a, b| {
                rank(&a.kind)
                    .cmp(&rank(&b.kind))
                    .then_with(|| a.name.cmp(&b.name))
            });
            Ok(Some(RelationDetails {
                columns,
                indexes,
                keys,
            }))
        })
    }

    /// A view as it was written; a table rebuilt from the catalog, which keeps no `CREATE TABLE`.
    fn ddl<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            let Some((id, kind)) = find(session, namespace, relation).await? else {
                return Ok(None);
            };
            if !create::may_see_definition(session, id).await? {
                return Ok(Some(format!(
                    "-- {}.{}: {}.\n",
                    bracket(namespace),
                    bracket(relation),
                    create::HIDDEN
                )));
            }
            if kind == RelationKind::View {
                let sql = format!("select definition from sys.sql_modules where object_id = {id}");
                let Some(row) = read_rows(session, &sql).await?.into_iter().next() else {
                    return Ok(None);
                };
                // `None` when the view was made `WITH ENCRYPTION`.
                let definition = Cells::new(row).optional_text()?;
                return Ok(Some(match definition {
                    Some(text) => format!("{};\n", text.trim().trim_end_matches(';').trim_end()),
                    None => format!(
                        "-- The definition of view {}.{} is encrypted.\n",
                        bracket(namespace),
                        bracket(relation)
                    ),
                }));
            }
            create::table_ddl(session, id, namespace, relation)
                .await
                .map(Some)
        })
    }

    fn create_table<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
        into: &'a str,
    ) -> BoxFuture<'a, Result<Option<TableScript>>> {
        Box::pin(async move {
            let Some((id, RelationKind::Table)) = find(session, namespace, relation).await? else {
                return Ok(None);
            };
            if !create::may_see_definition(session, id).await? {
                return Err(Error::Unsupported(format!(
                    "copying {relation}: {}",
                    create::HIDDEN
                )));
            }
            let columns = read_columns(session, &format!("o.object_id = {id}"))
                .await?
                .into_iter()
                .map(|(_, column)| column)
                .collect();
            create::table_script(session, id, columns, namespace, relation, into)
                .await
                .map(Some)
        })
    }

    fn table_facts<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
    ) -> BoxFuture<'a, Result<BTreeMap<String, TableFacts>>> {
        Box::pin(create::table_facts(session, namespace))
    }

    /// The base table column behind each column of the first result of `sql`, as `FOR BROWSE` reads
    /// it. `None` for an expression, and for a column of another database or server: an edit names
    /// the table without its database.
    fn query_origins<'a>(
        &'a self,
        session: &'a mut dyn Session,
        sql: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Option<RelationColumn>>>> {
        Box::pin(async move {
            let describe = format!(
                "select error_number, error_message, \
                   cast(case when source_server is null and source_database = db_name() \
                     then 1 else 0 end as bit), \
                   source_schema, source_table, source_column \
                 from sys.dm_exec_describe_first_result_set({}, null, 1) \
                 where is_hidden = 0 or error_number is not null \
                 order by column_ordinal",
                literal(sql)
            );
            let mut origins = Vec::new();
            for row in read_rows(session, &describe).await? {
                let mut cells = Cells::new(row);
                if let Some(code) = cells.optional_int()? {
                    let message = cells.optional_text()?.unwrap_or_default();
                    return Err(qd_core::Error::Database(qd_core::DbError {
                        code: Some(code.to_string()),
                        message,
                        detail: None,
                        hint: None,
                        position: None,
                    }));
                }
                cells.optional_text()?;
                let here = cells.bool()?;
                let source = (
                    cells.optional_text()?,
                    cells.optional_text()?,
                    cells.optional_text()?,
                );
                origins.push(match source {
                    (Some(namespace), Some(relation), Some(column)) if here => {
                        Some(RelationColumn {
                            namespace,
                            relation,
                            kind: RelationKind::Table,
                            column,
                        })
                    }
                    _ => None,
                });
            }
            Ok(origins)
        })
    }

    /// Foreign keys of the database's tables whose target is this one.
    fn references<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<Reference>>>> {
        Box::pin(async move {
            let Some((id, _)) = find(session, namespace, relation).await? else {
                return Ok(None);
            };
            let sql = format!(
                "select f.object_id, object_schema_name(f.parent_object_id), \
                   object_name(f.parent_object_id), f.name, pc.name, rc.name, \
                   f.delete_referential_action_desc, f.update_referential_action_desc \
                 from sys.foreign_keys f \
                 join sys.foreign_key_columns fc on fc.constraint_object_id = f.object_id \
                 join sys.columns pc on pc.object_id = fc.parent_object_id \
                   and pc.column_id = fc.parent_column_id \
                 join sys.columns rc on rc.object_id = fc.referenced_object_id \
                   and rc.column_id = fc.referenced_column_id \
                 where f.referenced_object_id = {id} \
                 order by f.object_id, fc.constraint_column_id"
            );
            let mut references: Vec<(i64, Reference)> = Vec::new();
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                let key = cells.int()?;
                let namespace = cells.text()?;
                let relation = cells.text()?;
                let name = cells.text()?;
                let column = cells.text()?;
                let referenced = cells.text()?;
                let on_delete = action(&cells.text()?);
                let on_update = action(&cells.text()?);
                match references.last_mut() {
                    Some((last, reference)) if *last == key => {
                        reference.columns.push(column);
                        reference.referenced.push(referenced);
                    }
                    _ => references.push((
                        key,
                        Reference {
                            name: Some(name),
                            namespace,
                            relation,
                            columns: vec![column],
                            referenced: vec![referenced],
                            on_delete,
                            on_update,
                        },
                    )),
                }
            }
            let mut references: Vec<Reference> = references
                .into_iter()
                .map(|(_, reference)| reference)
                .collect();
            references.sort_by(|a, b| {
                (&a.namespace, &a.relation, &a.name).cmp(&(&b.namespace, &b.relation, &b.name))
            });
            Ok(Some(references))
        })
    }

    /// DML triggers: `AFTER` or `INSTEAD OF`, once per statement. The definition is `None`
    /// without `VIEW DEFINITION`.
    fn triggers<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<TriggerInfo>>>> {
        Box::pin(async move {
            let Some((id, _)) = find(session, namespace, relation).await? else {
                return Ok(None);
            };
            let sql = format!(
                "select t.object_id, t.name, t.is_disabled, t.is_instead_of_trigger, \
                   e.type_desc, object_definition(t.object_id) \
                 from sys.triggers t join sys.trigger_events e on e.object_id = t.object_id \
                 where t.parent_class = 1 and t.parent_id = {id} \
                 order by t.object_id, e.type"
            );
            let mut triggers: Vec<(i64, TriggerInfo)> = Vec::new();
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                let trigger = cells.int()?;
                let name = cells.text()?;
                let disabled = cells.bool()?;
                let instead = cells.bool()?;
                let event = match cells.text()?.as_str() {
                    "INSERT" => TriggerEvent::Insert,
                    "UPDATE" => TriggerEvent::Update,
                    "DELETE" => TriggerEvent::Delete,
                    _ => return Err(unexpected("a trigger event")),
                };
                let definition = cells.optional_text()?;
                match triggers.last_mut() {
                    Some((last, info)) if *last == trigger => info.events.push(event),
                    _ => triggers.push((
                        trigger,
                        TriggerInfo {
                            name,
                            timing: if instead {
                                TriggerTiming::InsteadOf
                            } else {
                                TriggerTiming::After
                            },
                            events: vec![event],
                            row_level: false,
                            enabled: !disabled,
                            definition,
                            function: None,
                        },
                    )),
                }
            }
            let mut triggers: Vec<TriggerInfo> =
                triggers.into_iter().map(|(_, trigger)| trigger).collect();
            for trigger in &mut triggers {
                trigger.events.sort();
            }
            triggers.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(Some(triggers))
        })
    }

    /// Sizes from `sys.allocation_units`, which a user with only `SELECT` may read, unlike
    /// `sys.dm_db_partition_stats`.
    fn properties<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<RelationProperties>>> {
        Box::pin(async move {
            let Some((id, kind)) = find(session, namespace, relation).await? else {
                return Ok(None);
            };
            let sql = format!(
                "select convert(nvarchar(19), o.create_date, 126), \
                   convert(nvarchar(19), o.modify_date, 126), cast(p.value as nvarchar(max)), \
                   cast(isnull(has_perms_by_name(quotename(schema_name(o.schema_id)) + N'.' \
                     + quotename(o.name), N'OBJECT', N'VIEW DEFINITION'), 0) as bit) \
                 from sys.objects o \
                 left join sys.extended_properties p on p.class = 1 \
                   and p.major_id = o.object_id and p.minor_id = 0 \
                   and p.name = N'MS_Description' \
                 where o.object_id = {id}"
            );
            let Some(row) = read_rows(session, &sql).await?.into_iter().next() else {
                return Ok(None);
            };
            let mut cells = Cells::new(row);
            let mut properties = RelationProperties {
                created: cells.optional_text()?,
                modified: cells.optional_text()?,
                comment: cells.optional_text()?.filter(|c| !c.is_empty()),
                ..RelationProperties::default()
            };
            if !cells.bool()? {
                properties.limits.push(MetadataLimit::DefinitionsHidden);
            }
            if kind == RelationKind::View {
                return Ok(Some(properties));
            }
            let sql = format!(
                "select cast((select sum(rows) from sys.partitions \
                     where object_id = {id} and index_id in (0, 1)) as bigint), {SIZES} \
                 from {}",
                allocation_units(&format!("p.object_id = {id}")),
            );
            if let Some(row) = read_rows(session, &sql).await?.into_iter().next() {
                let mut cells = Cells::new(row);
                properties.estimated_rows = unsigned(cells.optional_int()?)?;
                properties.total_bytes = unsigned(cells.optional_int()?)?;
                properties.data_bytes = unsigned(cells.optional_int()?)?;
                properties.index_bytes = unsigned(cells.optional_int()?)?;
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
            let tables = format!(
                "select o.object_id from sys.objects o \
                 where o.schema_id = schema_id({}) and o.type = 'U' and o.is_ms_shipped = 0",
                literal(namespace)
            );
            let sql = format!(
                "select s.name, o.name, {SIZES} \
                 from {} \
                 join sys.objects o on o.object_id = u.object_id \
                 join sys.schemas s on s.schema_id = o.schema_id \
                 group by s.name, o.name",
                allocation_units(&format!("p.object_id in ({tables})")),
            );
            let mut sizes = BTreeMap::new();
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                if cells.text()? != namespace {
                    continue;
                }
                let name = cells.text()?;
                let total = unsigned(cells.optional_int()?)?;
                let data = unsigned(cells.optional_int()?)?;
                let index = unsigned(cells.optional_int()?)?;
                if let (Some(total_bytes), Some(data_bytes), Some(index_bytes)) =
                    (total, data, index)
                {
                    let size = TableSize {
                        total_bytes,
                        data_bytes,
                        index_bytes,
                    };
                    sizes.insert(name, size);
                }
            }
            Ok(sizes)
        })
    }
}

/// Total, data and index bytes of the rows of [`allocation_units`]: the total counts pages
/// reserved and not used yet, data and index only pages in use.
const SIZES: &str = "cast(sum(u.total_pages) as bigint) * 8192, \
     cast(sum(case when u.index_id in (0, 1) then u.used_pages else 0 end) as bigint) * 8192, \
     cast(sum(case when u.index_id > 1 then u.used_pages else 0 end) as bigint) * 8192";

/// The allocation units of the partitions `filter` keeps, as `u`. A LOB unit belongs to its
/// partition and the others to its heap or b-tree; joined on one `case`, SQL Server takes about 3 s
/// for a schema of 1,000 tables, and about 0.1 s as two joins.
fn allocation_units(filter: &str) -> String {
    format!(
        "(select p.object_id, p.index_id, a.total_pages, a.used_pages \
           from sys.partitions p \
           join sys.allocation_units a on a.container_id = p.hobt_id and a.type <> 2 \
           where {filter} \
         union all \
         select p.object_id, p.index_id, a.total_pages, a.used_pages \
           from sys.partitions p \
           join sys.allocation_units a on a.container_id = p.partition_id and a.type = 2 \
           where {filter}) u"
    )
}

fn unsigned(value: Option<i64>) -> Result<Option<u64>> {
    value
        .map(|n| u64::try_from(n).map_err(|_| unexpected("a size")))
        .transpose()
}

/// The words of `sys.foreign_keys`' `*_referential_action_desc`.
fn action(rule: &str) -> Option<FkAction> {
    Some(match rule {
        "NO_ACTION" => FkAction::NoAction,
        "CASCADE" => FkAction::Cascade,
        "SET_NULL" => FkAction::SetNull,
        "SET_DEFAULT" => FkAction::SetDefault,
        _ => return None,
    })
}

pub(crate) fn literal(text: &str) -> String {
    qd_sql::quote_literal(text, DbKind::SqlServer)
}

pub(crate) fn bracket(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// The object id of a table or view, and its kind.
async fn find(
    session: &mut dyn Session,
    namespace: &str,
    relation: &str,
) -> Result<Option<(i64, RelationKind)>> {
    let sql = format!(
        "select o.object_id, s.name, o.name, \
           cast(case when o.type = 'V' then 1 else 0 end as bit) \
         from sys.objects o join sys.schemas s on s.schema_id = o.schema_id \
         where s.name = {} and o.name = {} and o.type in ('U', 'V') and o.is_ms_shipped = 0",
        literal(namespace),
        literal(relation)
    );
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        let id = cells.int()?;
        if cells.text()? == namespace && cells.text()? == relation {
            let kind = if cells.bool()? {
                RelationKind::View
            } else {
                RelationKind::Table
            };
            return Ok(Some((id, kind)));
        }
    }
    Ok(None)
}

/// The type as a column definition writes it: `nvarchar(40)`, `decimal(10,2)`, `datetime2(7)`.
/// An alias type keeps its own name.
pub(crate) fn column_type(
    name: &str,
    max_length: i64,
    precision: i64,
    scale: i64,
    alias: bool,
) -> String {
    if alias {
        return name.to_owned();
    }
    let length = |chars: i64| {
        if max_length == -1 {
            "max".to_owned()
        } else {
            chars.to_string()
        }
    };
    match name {
        "varchar" | "char" | "varbinary" | "binary" => format!("{name}({})", length(max_length)),
        // Lengths count bytes, two to a character.
        "nvarchar" | "nchar" => format!("{name}({})", length(max_length / 2)),
        "decimal" | "numeric" => format!("{name}({precision},{scale})"),
        "datetime2" | "time" | "datetimeoffset" => format!("{name}({scale})"),
        // SQL Server 2025: an 8-byte header, then 4 bytes for each float32. `vector_dimensions`
        // says the same, but older servers have no such column.
        "vector" => format!("vector({})", (max_length - 8) / 4),
        _ => name.to_owned(),
    }
}

/// The length a character or binary type allows, in characters; `None` for `max`.
fn characters(name: &str, max_length: i64) -> Option<u32> {
    if max_length == -1 {
        return None;
    }
    let length = match name {
        "varchar" | "char" | "varbinary" | "binary" => max_length,
        // Two bytes to a character.
        "nvarchar" | "nchar" => max_length / 2,
        _ => return None,
    };
    u32::try_from(length).ok()
}

/// The columns of the relations `filter` picks (over `sys.objects o` and `sys.schemas s`), with
/// the namespace and relation each belongs to, in column order.
async fn read_columns(
    session: &mut dyn Session,
    filter: &str,
) -> Result<Vec<((String, String), ColumnInfo)>> {
    let sql = format!(
        "select s.name, o.name, c.name, t.name, c.max_length, c.precision, c.scale, \
           t.is_user_defined, c.is_nullable, \
           case when c.is_identity = 0 and c.is_computed = 0 \
             then object_definition(c.default_object_id) end, \
           cast(p.value as nvarchar(max)), c.is_identity, c.is_computed, cc.definition, \
           cast(isnull(cc.is_persisted, 0) as bit), c.collation_name, \
           cast(case when exists (select 1 from sys.indexes i \
               join sys.index_columns ic on ic.object_id = i.object_id \
                 and ic.index_id = i.index_id \
               where i.object_id = c.object_id and i.is_primary_key = 1 \
                 and ic.column_id = c.column_id) \
             then 1 else 0 end as bit), c.generated_always_type \
         from sys.columns c \
         join sys.objects o on o.object_id = c.object_id \
         join sys.schemas s on s.schema_id = o.schema_id \
         join sys.types t on t.user_type_id = c.user_type_id \
         left join sys.computed_columns cc on cc.object_id = c.object_id \
           and cc.column_id = c.column_id \
         left join sys.extended_properties p on p.class = 1 and p.major_id = c.object_id \
           and p.minor_id = c.column_id and p.name = N'MS_Description' \
         where {filter} and o.type in ('U', 'V') \
         order by o.name, c.column_id"
    );
    read_rows(session, &sql)
        .await?
        .into_iter()
        .map(|row| {
            let mut cells = Cells::new(row);
            let relation = (cells.text()?, cells.text()?);
            let name = cells.text()?;
            let type_name = cells.text()?;
            let (max_length, precision, scale) = (cells.int()?, cells.int()?, cells.int()?);
            let alias = cells.bool()?;
            let nullable = cells.bool()?;
            let default = cells.optional_text()?;
            let comment = cells.optional_text()?.filter(|c| !c.is_empty());
            let identity = cells.bool()?;
            let computed = cells.bool()?;
            let expression = cells.optional_text()?;
            let stored = cells.bool()?;
            let collation = cells.optional_text()?;
            let primary_key = cells.bool()?;
            // The period of a temporal table: the server fills it, and refuses a value.
            let period = match cells.int()? {
                0 => None,
                1 => Some("row start"),
                2 => Some("row end"),
                _ => Some("ledger"),
            };
            let generated = if computed {
                Some(Generated { expression, stored })
            } else {
                period.map(|expression| Generated {
                    expression: Some(expression.to_owned()),
                    stored: true,
                })
            };
            let decimal = !alias && matches!(type_name.as_str(), "decimal" | "numeric");
            Ok((
                relation,
                ColumnInfo {
                    name,
                    type_name: column_type(&type_name, max_length, precision, scale, alias),
                    nullable,
                    default,
                    comment,
                    primary_key,
                    length: (!alias)
                        .then(|| characters(&type_name, max_length))
                        .flatten(),
                    precision: u32::try_from(precision).ok().filter(|_| decimal),
                    scale: i32::try_from(scale).ok().filter(|_| decimal),
                    auto: identity.then_some(AutoKind::Identity { always: false }),
                    generated,
                    collation,
                },
            ))
        })
        .collect()
}

async fn read_indexes(session: &mut dyn Session, id: i64) -> Result<Vec<IndexInfo>> {
    let sql = format!(
        "select i.index_id, i.name, i.is_unique, i.is_primary_key, c.name, i.type_desc, \
           i.filter_definition, i.is_disabled, ic.is_descending_key, ic.is_included_column \
         from sys.indexes i \
         join sys.index_columns ic on ic.object_id = i.object_id and ic.index_id = i.index_id \
         join sys.columns c on c.object_id = ic.object_id and c.column_id = ic.column_id \
         where i.object_id = {id} and i.index_id > 0 and i.is_hypothetical = 0 \
         order by i.index_id, ic.is_included_column, ic.key_ordinal, ic.index_column_id"
    );
    let mut indexes: Vec<(i64, IndexInfo)> = Vec::new();
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        let index_id = cells.int()?;
        let name = cells.text()?;
        let unique = cells.bool()?;
        let primary = cells.bool()?;
        let column = cells.text()?;
        let method = cells.text()?;
        let predicate = cells.optional_text()?;
        let disabled = cells.bool()?;
        let descending = cells.bool()?;
        let included = cells.bool()?;
        if indexes.last().is_none_or(|(last, _)| *last != index_id) {
            indexes.push((
                index_id,
                IndexInfo {
                    name,
                    columns: Vec::new(),
                    unique,
                    primary,
                    method: Some(method),
                    descending: Vec::new(),
                    include: Vec::new(),
                    predicate,
                    usable: !disabled,
                },
            ));
        }
        let (_, index) = indexes.last_mut().expect("pushed above");
        if included {
            index.include.push(column);
        } else {
            index.columns.push(column);
            index.descending.push(descending);
        }
    }
    let mut indexes: Vec<IndexInfo> = indexes.into_iter().map(|(_, index)| index).collect();
    indexes.sort_by(|a, b| b.primary.cmp(&a.primary).then_with(|| a.name.cmp(&b.name)));
    Ok(indexes)
}

async fn read_unique_keys(session: &mut dyn Session, id: i64) -> Result<Vec<KeyInfo>> {
    let sql = format!(
        "select k.name, cast(case when k.type = 'PK' then 1 else 0 end as bit), c.name \
         from sys.key_constraints k \
         join sys.index_columns ic on ic.object_id = k.parent_object_id \
           and ic.index_id = k.unique_index_id \
         join sys.columns c on c.object_id = ic.object_id and c.column_id = ic.column_id \
         where k.parent_object_id = {id} and ic.is_included_column = 0 \
         order by k.name, ic.key_ordinal"
    );
    let mut keys: Vec<KeyInfo> = Vec::new();
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        let name = cells.text()?;
        let primary = cells.bool()?;
        let column = cells.text()?;
        match keys.last_mut() {
            Some(key) if key.name.as_deref() == Some(name.as_str()) => key.columns.push(column),
            _ => keys.push(KeyInfo {
                name: Some(name),
                kind: if primary {
                    KeyKind::Primary
                } else {
                    KeyKind::Unique
                },
                columns: vec![column],
            }),
        }
    }
    Ok(keys)
}

async fn read_foreign_keys(session: &mut dyn Session, id: i64) -> Result<Vec<KeyInfo>> {
    let sql = format!(
        "select f.name, pc.name, object_schema_name(f.referenced_object_id), \
           object_name(f.referenced_object_id), rc.name, f.delete_referential_action_desc, \
           f.update_referential_action_desc, f.is_disabled, f.is_not_trusted \
         from sys.foreign_keys f \
         join sys.foreign_key_columns fc on fc.constraint_object_id = f.object_id \
         join sys.columns pc on pc.object_id = fc.parent_object_id \
           and pc.column_id = fc.parent_column_id \
         join sys.columns rc on rc.object_id = fc.referenced_object_id \
           and rc.column_id = fc.referenced_column_id \
         where f.parent_object_id = {id} \
         order by f.name, fc.constraint_column_id"
    );
    let mut keys: Vec<KeyInfo> = Vec::new();
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        let name = cells.text()?;
        let column = cells.text()?;
        let target_namespace = cells.text()?;
        let target_relation = cells.text()?;
        let target_column = cells.text()?;
        let on_delete = action(&cells.text()?);
        let on_update = action(&cells.text()?);
        let disabled = cells.bool()?;
        let not_trusted = cells.bool()?;
        match keys.last_mut() {
            Some(key) if key.name.as_deref() == Some(name.as_str()) => {
                key.columns.push(column);
                if let KeyKind::Foreign { columns, .. } = &mut key.kind {
                    columns.push(target_column);
                }
            }
            _ => keys.push(KeyInfo {
                name: Some(name),
                kind: KeyKind::Foreign {
                    namespace: target_namespace,
                    relation: target_relation,
                    columns: vec![target_column],
                    on_delete,
                    on_update,
                    deferrable: None,
                    enforced: Some(!disabled),
                    validated: Some(!not_trusted),
                },
                columns: vec![column],
            }),
        }
    }
    Ok(keys)
}

async fn read_checks(session: &mut dyn Session, id: i64) -> Result<Vec<KeyInfo>> {
    let sql = format!(
        "select k.name, k.definition, c.name, k.is_disabled, k.is_not_trusted \
         from sys.check_constraints k \
         left join sys.columns c on c.object_id = k.parent_object_id \
           and c.column_id = k.parent_column_id \
         where k.parent_object_id = {id} \
         order by k.name"
    );
    read_rows(session, &sql)
        .await?
        .into_iter()
        .map(|row| {
            let mut cells = Cells::new(row);
            let name = cells.text()?;
            let expression = cells.optional_text()?.unwrap_or_default();
            let column = cells.optional_text()?;
            let disabled = cells.bool()?;
            let not_trusted = cells.bool()?;
            Ok(KeyInfo {
                name: Some(name),
                kind: KeyKind::Check {
                    expression,
                    enforced: Some(!disabled),
                    validated: Some(!not_trusted),
                },
                columns: column.into_iter().collect(),
            })
        })
        .collect()
}

fn rank(kind: &KeyKind) -> u8 {
    match kind {
        KeyKind::Primary => 0,
        KeyKind::Unique => 1,
        KeyKind::Foreign { .. } => 2,
        KeyKind::Check { .. } => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_types_as_a_definition_writes_them() {
        assert_eq!(column_type("nvarchar", 80, 0, 0, false), "nvarchar(40)");
        assert_eq!(column_type("nvarchar", -1, 0, 0, false), "nvarchar(max)");
        assert_eq!(column_type("varbinary", -1, 0, 0, false), "varbinary(max)");
        assert_eq!(column_type("char", 10, 0, 0, false), "char(10)");
        assert_eq!(column_type("decimal", 9, 10, 2, false), "decimal(10,2)");
        assert_eq!(column_type("datetime2", 8, 27, 7, false), "datetime2(7)");
        assert_eq!(column_type("int", 4, 10, 0, false), "int");
        assert_eq!(column_type("vector", 20, 0, 0, false), "vector(3)");
        assert_eq!(column_type("vector", 6_404, 0, 0, false), "vector(1599)");
        assert_eq!(column_type("json", -1, 0, 0, false), "json");
        assert_eq!(column_type("sysname", 256, 0, 0, false), "sysname");
        assert_eq!(column_type("phone", 20, 0, 0, true), "phone");
    }

    #[test]
    fn lengths_count_characters() {
        assert_eq!(characters("nvarchar", 80), Some(40));
        assert_eq!(characters("nvarchar", -1), None);
        assert_eq!(characters("nchar", 2), Some(1));
        assert_eq!(characters("varchar", -1), None);
        assert_eq!(characters("varchar", 8_000), Some(8_000));
        assert_eq!(characters("varbinary", 16), Some(16));
        assert_eq!(characters("int", 4), None);
        assert_eq!(characters("decimal", 9), None);
    }

    #[test]
    fn names_go_in_brackets() {
        assert_eq!(bracket("a]b"), "[a]]b]");
    }
}
