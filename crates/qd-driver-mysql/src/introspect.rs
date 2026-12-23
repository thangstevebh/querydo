//! Metadata from `information_schema`, DDL from `SHOW CREATE TABLE`, read with the session's own
//! statements. Names reach the server as literals from `qd_sql::quote_literal`.
//!
//! `information_schema` may compare names without case (MariaDB does), so every row is checked
//! against the exact name asked for.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use qd_core::{
    AutoKind, ColumnInfo, DbKind, Error, FkAction, Generated, IndexInfo, KeyInfo, KeyKind,
    MetadataLimit, Namespace, Reference, Relation, RelationDetails, RelationKind,
    RelationProperties, Result, TableSize, TriggerEvent, TriggerInfo, TriggerTiming,
};
use qd_driver::{
    BoxFuture, Cells, Introspector, Session, TableFacts, TableScript, read_rows, unexpected,
};

use crate::create;
use crate::grants::may_see_triggers;

pub(crate) struct MySqlIntrospector;

/// `ER_NO_SUCH_TABLE`, the same on MySQL and MariaDB.
const NO_SUCH_TABLE: &str = "1146";

impl Introspector for MySqlIntrospector {
    fn namespaces<'a>(
        &'a self,
        session: &'a mut dyn Session,
    ) -> BoxFuture<'a, Result<Vec<Namespace>>> {
        Box::pin(async move {
            let sql = "select schema_name, coalesce(schema_name = database(), 0) \
                       from information_schema.schemata \
                       where schema_name not in \
                         ('mysql', 'sys', 'performance_schema', 'information_schema')";
            let mut namespaces = read_rows(session, sql)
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
                "select table_schema, table_name, table_type, table_comment \
                 from information_schema.tables \
                 where table_schema = {} \
                   and table_type in ('BASE TABLE', 'VIEW', 'SYSTEM VERSIONED')",
                literal(namespace)
            );
            let mut relations = Vec::new();
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                if cells.text()? != namespace {
                    continue;
                }
                let name = cells.text()?;
                let kind = match cells.text()?.as_str() {
                    "VIEW" => RelationKind::View,
                    _ => RelationKind::Table,
                };
                // A view's comment is always the word `VIEW`.
                let comment = cells
                    .optional_text()?
                    .filter(|comment| !comment.is_empty() && kind == RelationKind::Table);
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
                "table_schema = {} and table_name in ({})",
                literal(namespace),
                names.join(", ")
            );
            let mariadb = is_mariadb(session);
            let mut out: BTreeMap<String, Vec<ColumnInfo>> = BTreeMap::new();
            for (relation, column) in read_columns(session, &filter, mariadb).await? {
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
            if !exists(session, namespace, relation).await? {
                return Ok(None);
            }
            let mariadb = is_mariadb(session);
            let filter = format!(
                "table_schema = {} and table_name = {}",
                literal(namespace),
                literal(relation)
            );
            let exact = |found: &(String, String)| found.0 == namespace && found.1 == relation;
            let columns = read_columns(session, &filter, mariadb)
                .await?
                .into_iter()
                .filter(|(found, _)| exact(found))
                .map(|(_, column)| column)
                .collect();
            let indexes = read_indexes(session, &filter, mariadb, namespace, relation).await?;
            let keys = read_keys(session, namespace, relation, mariadb).await?;
            Ok(Some(RelationDetails {
                columns,
                indexes,
                keys,
            }))
        })
    }

    fn ddl<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            let ddl = show_create(session, namespace, relation).await?;
            Ok(ddl.map(|ddl| format!("{ddl};\n")))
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
            let columns = self
                .columns(session, namespace, &[relation])
                .await?
                .remove(relation);
            let Some(columns) = columns else {
                return Ok(None);
            };
            let ddl = show_create(session, namespace, relation).await?;
            let Some(ddl) = ddl.filter(|ddl| ddl.starts_with("CREATE TABLE ")) else {
                return Ok(None);
            };
            create::script(&ddl, columns, namespace, relation, into).map(Some)
        })
    }

    fn table_facts<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
    ) -> BoxFuture<'a, Result<BTreeMap<String, TableFacts>>> {
        Box::pin(create::table_facts(session, namespace))
    }

    /// Keys of every database on the server, `referenced_table_*` naming this table. A user who
    /// cannot read a table does not see its keys.
    fn references<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<Reference>>>> {
        Box::pin(async move {
            if !exists(session, namespace, relation).await? {
                return Ok(None);
            }
            let sql = format!(
                "select k.referenced_table_schema, k.referenced_table_name, k.table_schema, \
                   k.table_name, k.constraint_name, k.column_name, k.referenced_column_name, \
                   r.delete_rule, r.update_rule \
                 from information_schema.key_column_usage k \
                 left join information_schema.referential_constraints r \
                   on r.constraint_schema = k.constraint_schema \
                   and r.constraint_name = k.constraint_name and r.table_name = k.table_name \
                 where k.referenced_table_schema = {} and k.referenced_table_name = {} \
                 order by k.table_schema, k.table_name, k.constraint_name, k.ordinal_position",
                literal(namespace),
                literal(relation)
            );
            let mut references: Vec<Reference> = Vec::new();
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                if cells.optional_text()?.as_deref() != Some(namespace)
                    || cells.optional_text()?.as_deref() != Some(relation)
                {
                    continue;
                }
                let (schema, table, name) = (cells.text()?, cells.text()?, cells.text()?);
                let column = cells.text()?;
                let referenced = cells
                    .optional_text()?
                    .ok_or_else(|| unexpected("referenced column"))?;
                let on_delete = cells.optional_text()?.as_deref().and_then(action);
                let on_update = cells.optional_text()?.as_deref().and_then(action);
                match references.last_mut() {
                    Some(last)
                        if last.namespace == schema
                            && last.relation == table
                            && last.name.as_deref() == Some(name.as_str()) =>
                    {
                        last.columns.push(column);
                        last.referenced.push(referenced);
                    }
                    _ => references.push(Reference {
                        name: Some(name),
                        namespace: schema,
                        relation: table,
                        columns: vec![column],
                        referenced: vec![referenced],
                        on_delete,
                        on_update,
                    }),
                }
            }
            references.sort_by(|a, b| {
                (&a.namespace, &a.relation, &a.name).cmp(&(&b.namespace, &b.relation, &b.name))
            });
            Ok(Some(references))
        })
    }

    /// Only the triggers the user may change are listed (`TRIGGER` privilege): without it the
    /// table's properties have [`MetadataLimit::TriggersNeedPrivilege`].
    fn triggers<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<TriggerInfo>>>> {
        Box::pin(async move {
            if !exists(session, namespace, relation).await? {
                return Ok(None);
            }
            let sql = format!(
                "select event_object_schema, event_object_table, trigger_name, action_timing, \
                   event_manipulation, action_statement \
                 from information_schema.triggers \
                 where event_object_schema = {} and event_object_table = {}",
                literal(namespace),
                literal(relation)
            );
            let mut triggers = Vec::new();
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                if cells.text()? != namespace || cells.text()? != relation {
                    continue;
                }
                let name = cells.text()?;
                let timing_word = cells.text()?;
                let event_word = cells.text()?;
                let statement = cells.text()?;
                let timing = match timing_word.as_str() {
                    "BEFORE" => TriggerTiming::Before,
                    "AFTER" => TriggerTiming::After,
                    _ => return Err(unexpected("a trigger timing")),
                };
                let event = match event_word.as_str() {
                    "INSERT" => TriggerEvent::Insert,
                    "UPDATE" => TriggerEvent::Update,
                    "DELETE" => TriggerEvent::Delete,
                    _ => return Err(unexpected("a trigger event")),
                };
                // `SHOW CREATE TRIGGER` would cost a round trip per trigger and adds the definer.
                let definition = format!(
                    "CREATE TRIGGER {} {timing_word} {event_word} ON {} FOR EACH ROW {statement}",
                    identifier(&name),
                    identifier(relation)
                );
                triggers.push(TriggerInfo {
                    name,
                    timing,
                    events: vec![event],
                    row_level: true,
                    enabled: true,
                    definition: Some(definition),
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
            let (schema, table) = (literal(namespace), literal(relation));
            let sql = format!(
                "select table_schema, table_name, table_type, table_rows, data_length, \
                   index_length, engine, table_collation, \
                   date_format(create_time, '%Y-%m-%dT%H:%i:%s'), \
                   date_format(update_time, '%Y-%m-%dT%H:%i:%s'), auto_increment, table_comment \
                 from information_schema.tables \
                 where table_schema = {schema} and table_name = {table}"
            );
            let mut found = None;
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                if cells.text()? == namespace && cells.text()? == relation {
                    found = Some(cells);
                    break;
                }
            }
            let Some(mut cells) = found else {
                return Ok(None);
            };
            let mut properties = RelationProperties::default();
            if cells.text()? == "VIEW" {
                return Ok(Some(properties));
            }
            properties.estimated_rows = unsigned(cells.optional_int()?)?;
            properties.data_bytes = unsigned(cells.optional_int()?)?;
            properties.index_bytes = unsigned(cells.optional_int()?)?;
            if let (Some(data), Some(index)) = (properties.data_bytes, properties.index_bytes) {
                properties.total_bytes = Some(data + index);
            }
            let engine = cells.optional_text()?;
            let collation = cells.optional_text()?;
            properties.created = cells.optional_text()?;
            properties.modified = cells.optional_text()?;
            let next = cells.optional_int()?;
            properties.comment = cells.optional_text()?.filter(|c| !c.is_empty());
            for (label, value) in [
                ("Engine", engine),
                ("Collation", collation),
                ("Next auto-increment", next.map(|n| n.to_string())),
            ] {
                if let Some(value) = value {
                    properties.extra.push((label.to_owned(), value));
                }
            }
            let grants = read_rows(session, "show grants")
                .await?
                .into_iter()
                .map(|row| Cells::new(row).text())
                .collect::<Result<Vec<_>>>()?;
            if !may_see_triggers(&grants, namespace, relation) {
                properties.limits.push(MetadataLimit::TriggersNeedPrivilege);
            }
            // MariaDB lists a key to a user with only `SELECT`, but not its rules.
            let sql = format!(
                "select (select count(distinct constraint_name) \
                   from information_schema.key_column_usage \
                   where table_schema = {schema} and table_name = {table} \
                     and referenced_table_name is not null) \
                 > (select count(*) from information_schema.referential_constraints \
                   where constraint_schema = {schema} and table_name = {table})"
            );
            if let Some(row) = read_rows(session, &sql).await?.pop()
                && Cells::new(row).bool()?
            {
                properties.limits.push(MetadataLimit::ForeignKeyRulesHidden);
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
            let sql = format!(
                "select table_schema, table_name, data_length, index_length \
                 from information_schema.tables \
                 where table_schema = {} and table_type in ('BASE TABLE', 'SYSTEM VERSIONED')",
                literal(namespace)
            );
            let mut sizes = BTreeMap::new();
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                if cells.text()? != namespace {
                    continue;
                }
                let name = cells.text()?;
                let data = unsigned(cells.optional_int()?)?;
                let index = unsigned(cells.optional_int()?)?;
                if let (Some(data_bytes), Some(index_bytes)) = (data, index) {
                    let size = TableSize {
                        total_bytes: data_bytes + index_bytes,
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

async fn show_create(
    session: &mut dyn Session,
    namespace: &str,
    relation: &str,
) -> Result<Option<String>> {
    // `SHOW CREATE` takes names, not strings: always quoted, so no keyword list is needed.
    let sql = format!(
        "show create table {}.{}",
        identifier(namespace),
        identifier(relation)
    );
    let rows = match read_rows(session, &sql).await {
        Ok(rows) => rows,
        Err(Error::Database(error)) if error.code.as_deref() == Some(NO_SUCH_TABLE) => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    let mut cells = Cells::new(row);
    cells.text()?;
    Ok(Some(cells.text()?))
}

fn unsigned(value: Option<i64>) -> Result<Option<u64>> {
    value
        .map(|n| u64::try_from(n).map_err(|_| unexpected("a count")))
        .transpose()
}

/// The rule words of `referential_constraints`.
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

pub(crate) fn literal(text: &str) -> String {
    qd_sql::quote_literal(text, DbKind::MySql)
}

pub(crate) fn identifier(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn is_mariadb(session: &dyn Session) -> bool {
    session.server().product == "MariaDB"
}

async fn exists(session: &mut dyn Session, namespace: &str, relation: &str) -> Result<bool> {
    let sql = format!(
        "select table_schema, table_name from information_schema.tables \
         where table_schema = {} and table_name = {}",
        literal(namespace),
        literal(relation)
    );
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        if cells.text()? == namespace && cells.text()? == relation {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Columns with the namespace and relation each belongs to, in column order.
async fn read_columns(
    session: &mut dyn Session,
    filter: &str,
    mariadb: bool,
) -> Result<Vec<((String, String), ColumnInfo)>> {
    let sql = format!(
        "select table_schema, table_name, column_name, column_type, is_nullable, \
           column_default, extra, column_comment, data_type, character_maximum_length, \
           numeric_precision, numeric_scale, generation_expression, collation_name \
         from information_schema.columns where {filter} \
         order by table_name, ordinal_position"
    );
    let mut columns = read_rows(session, &sql)
        .await?
        .into_iter()
        .map(|row| {
            let mut cells = Cells::new(row);
            let relation = (cells.text()?, cells.text()?);
            let name = cells.text()?;
            let type_name = cells.text()?;
            let nullable = cells.text()? == "YES";
            let default = cells.optional_text()?;
            let extra = cells.optional_text()?.unwrap_or_default().to_lowercase();
            let comment = cells.optional_text()?.filter(|c| !c.is_empty());
            let data_type = cells.text()?.to_lowercase();
            let length = cells.optional_int()?;
            let precision = cells.optional_int()?;
            let scale = cells.optional_int()?;
            let expression = cells.optional_text()?.filter(|e| !e.is_empty());
            let collation = cells.optional_text()?;
            let generated = (extra.contains("generated") && !extra.contains("default_generated"))
                .then(|| Generated {
                    expression,
                    stored: extra.contains("stored"),
                });
            let auto = extra
                .contains("auto_increment")
                .then_some(AutoKind::AutoIncrement);
            let default = default
                // MariaDB writes a missing default as the word NULL; a string would be quoted.
                .filter(|default| !(mariadb && default == "NULL"))
                .filter(|_| generated.is_none() && auto.is_none());
            let sized = |n: Option<i64>| n.and_then(|n| u32::try_from(n).ok());
            let length = ["char", "varchar", "binary", "varbinary"]
                .contains(&data_type.as_str())
                .then(|| sized(length))
                .flatten();
            let decimal = data_type == "decimal";
            Ok((
                relation,
                ColumnInfo {
                    name,
                    type_name,
                    nullable,
                    default,
                    comment,
                    primary_key: false,
                    length,
                    precision: sized(precision).filter(|_| decimal),
                    scale: scale
                        .and_then(|n| i32::try_from(n).ok())
                        .filter(|_| decimal),
                    auto,
                    generated,
                    collation,
                },
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let primary = read_primary_keys(session, filter).await?;
    for (relation, column) in &mut columns {
        column.primary_key =
            primary.contains(&(relation.0.clone(), relation.1.clone(), column.name.clone()));
    }
    Ok(columns)
}

/// The columns of each primary key, as (namespace, relation, column). Not `column_key = 'PRI'`,
/// which a table without a primary key shows on a unique, not null column; and a query of its
/// own, since `statistics` in a subquery per column takes minutes on MariaDB with 1,000 tables.
async fn read_primary_keys(
    session: &mut dyn Session,
    filter: &str,
) -> Result<HashSet<(String, String, String)>> {
    let sql = format!(
        "select table_schema, table_name, column_name from information_schema.statistics \
         where {filter} and index_name = 'PRIMARY'"
    );
    read_rows(session, &sql)
        .await?
        .into_iter()
        .map(|row| {
            let mut cells = Cells::new(row);
            Ok((cells.text()?, cells.text()?, cells.text()?))
        })
        .collect()
}

async fn read_indexes(
    session: &mut dyn Session,
    filter: &str,
    mariadb: bool,
    namespace: &str,
    relation: &str,
) -> Result<Vec<IndexInfo>> {
    // MariaDB has no functional indexes, nor the column that describes them, and says `ignored`
    // where MySQL says `is_visible`.
    let (expression, usable) = if mariadb {
        ("null", "ignored = 'NO'")
    } else {
        ("expression", "is_visible = 'YES'")
    };
    let sql = format!(
        "select table_schema, table_name, index_name, non_unique, column_name, {expression}, \
           index_type, collation = 'D', {usable} \
         from information_schema.statistics where {filter} \
         order by index_name, seq_in_index"
    );
    let mut indexes: Vec<IndexInfo> = Vec::new();
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        if cells.text()? != namespace || cells.text()? != relation {
            continue;
        }
        let name = cells.text()?;
        let unique = !cells.bool()?;
        let column = cells.optional_text()?;
        let expression = cells.optional_text()?;
        let column = column
            .or(expression)
            .ok_or_else(|| unexpected("index column"))?;
        let method = cells.optional_text()?;
        let descending = cells.optional_bool()?.unwrap_or(false);
        let usable = cells.bool()?;
        match indexes.last_mut() {
            Some(index) if index.name == name => {
                index.columns.push(column);
                index.descending.push(descending);
            }
            _ => indexes.push(IndexInfo {
                primary: name == "PRIMARY",
                name,
                columns: vec![column],
                unique,
                method,
                descending: vec![descending],
                include: Vec::new(),
                predicate: None,
                usable,
            }),
        }
    }
    indexes.sort_by(|a, b| b.primary.cmp(&a.primary).then_with(|| a.name.cmp(&b.name)));
    Ok(indexes)
}

async fn read_keys(
    session: &mut dyn Session,
    namespace: &str,
    relation: &str,
    mariadb: bool,
) -> Result<Vec<KeyInfo>> {
    let (schema, table) = (literal(namespace), literal(relation));
    // Two reads joined here: MariaDB opens every table of the schema for the joined query.
    let sql = format!(
        "select table_schema, table_name, constraint_name, constraint_type \
         from information_schema.table_constraints \
         where table_schema = {schema} and table_name = {table} \
           and constraint_type in ('PRIMARY KEY', 'UNIQUE', 'FOREIGN KEY', 'CHECK')"
    );
    let mut keys: Vec<KeyInfo> = Vec::new();
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        if cells.text()? != namespace || cells.text()? != relation {
            continue;
        }
        let name = cells.text()?;
        let kind = match cells.text()?.as_str() {
            "PRIMARY KEY" => KeyKind::Primary,
            "UNIQUE" => KeyKind::Unique,
            "FOREIGN KEY" => foreign_key(),
            _ => KeyKind::Check {
                expression: String::new(),
                enforced: None,
                validated: None,
            },
        };
        keys.push(KeyInfo {
            name: Some(name),
            kind,
            columns: Vec::new(),
        });
    }

    let sql = format!(
        "select table_schema, table_name, constraint_name, column_name, \
           referenced_table_schema, referenced_table_name, referenced_column_name \
         from information_schema.key_column_usage \
         where table_schema = {schema} and table_name = {table} \
         order by constraint_name, ordinal_position"
    );
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        if cells.text()? != namespace || cells.text()? != relation {
            continue;
        }
        let name = cells.text()?;
        let column = cells.text()?;
        let target = (
            cells.optional_text()?,
            cells.optional_text()?,
            cells.optional_text()?,
        );
        let at = match keys
            .iter()
            .position(|key| key.name.as_deref() == Some(name.as_str()))
        {
            Some(at) => at,
            // MariaDB shows a user with only `SELECT` no `table_constraints`, but these rows.
            None => {
                let kind = match (&target.1, name.as_str()) {
                    (Some(_), _) => foreign_key(),
                    (None, "PRIMARY") => KeyKind::Primary,
                    (None, _) => KeyKind::Unique,
                };
                keys.push(KeyInfo {
                    name: Some(name),
                    kind,
                    columns: Vec::new(),
                });
                keys.len() - 1
            }
        };
        let key = &mut keys[at];
        key.columns.push(column);
        if let KeyKind::Foreign {
            namespace,
            relation,
            columns,
            ..
        } = &mut key.kind
        {
            *namespace = target.0.ok_or_else(|| unexpected("referenced schema"))?;
            *relation = target.1.ok_or_else(|| unexpected("referenced table"))?;
            columns.push(target.2.ok_or_else(|| unexpected("referenced column"))?);
        }
    }

    if keys
        .iter()
        .any(|key| matches!(key.kind, KeyKind::Foreign { .. }))
    {
        let rules = read_rules(session, namespace, relation).await?;
        for key in &mut keys {
            if let (
                KeyKind::Foreign {
                    on_delete,
                    on_update,
                    ..
                },
                Some(name),
            ) = (&mut key.kind, &key.name)
                && let Some((delete, update)) = rules.get(name)
            {
                (*on_delete, *on_update) = (*delete, *update);
            }
        }
    }
    if keys
        .iter()
        .any(|key| matches!(key.kind, KeyKind::Check { .. }))
    {
        let clauses = read_check_clauses(session, namespace, relation, mariadb).await?;
        for key in &mut keys {
            if let (
                KeyKind::Check {
                    expression,
                    enforced,
                    ..
                },
                Some(name),
            ) = (&mut key.kind, &key.name)
                && let Some(clause) = clauses.get(name)
            {
                (*expression, *enforced) = (clause.expression.clone(), clause.enforced);
            }
        }
    }
    keys.sort_by(|a, b| {
        rank(&a.kind)
            .cmp(&rank(&b.kind))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(keys)
}

/// A foreign key whose columns and target are read next.
fn foreign_key() -> KeyKind {
    KeyKind::Foreign {
        namespace: String::new(),
        relation: String::new(),
        columns: Vec::new(),
        on_delete: None,
        on_update: None,
        deferrable: None,
        enforced: None,
        validated: None,
    }
}

/// `ON DELETE` and `ON UPDATE` of each foreign key, by name. MariaDB shows no row to a user with
/// only `SELECT`.
async fn read_rules(
    session: &mut dyn Session,
    namespace: &str,
    relation: &str,
) -> Result<HashMap<String, (Option<FkAction>, Option<FkAction>)>> {
    let sql = format!(
        "select constraint_schema, table_name, constraint_name, delete_rule, update_rule \
         from information_schema.referential_constraints \
         where constraint_schema = {} and table_name = {}",
        literal(namespace),
        literal(relation)
    );
    let mut rules = HashMap::new();
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        if cells.text()? != namespace || cells.text()? != relation {
            continue;
        }
        let name = cells.text()?;
        let delete = action(&cells.text()?);
        rules.insert(name, (delete, action(&cells.text()?)));
    }
    Ok(rules)
}

struct CheckClause {
    expression: String,
    /// MySQL only: MariaDB enforces every check unless the session turns them all off.
    enforced: Option<bool>,
}

/// Check names are unique per database in MySQL, per table in MariaDB, whose
/// `check_constraints` names the table.
async fn read_check_clauses(
    session: &mut dyn Session,
    namespace: &str,
    relation: &str,
    mariadb: bool,
) -> Result<BTreeMap<String, CheckClause>> {
    let (schema, table) = (literal(namespace), literal(relation));
    let sql = if mariadb {
        format!(
            "select constraint_schema, table_name, constraint_name, check_clause, null \
             from information_schema.check_constraints \
             where constraint_schema = {schema} and table_name = {table}"
        )
    } else {
        format!(
            "select cc.constraint_schema, tc.table_name, cc.constraint_name, cc.check_clause, \
               tc.enforced \
             from information_schema.check_constraints cc \
             join information_schema.table_constraints tc \
               on tc.constraint_schema = cc.constraint_schema \
               and tc.constraint_name = cc.constraint_name and tc.constraint_type = 'CHECK' \
             where tc.table_schema = {schema} and tc.table_name = {table}"
        )
    };
    let mut clauses = BTreeMap::new();
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        if cells.text()? != namespace || cells.text()? != relation {
            continue;
        }
        let name = cells.text()?;
        let expression = cells.text()?;
        let enforced = cells.optional_text()?.map(|enforced| enforced == "YES");
        clauses.insert(
            name,
            CheckClause {
                expression,
                enforced,
            },
        );
    }
    Ok(clauses)
}

fn rank(kind: &KeyKind) -> u8 {
    match kind {
        KeyKind::Primary => 0,
        KeyKind::Unique => 1,
        KeyKind::Foreign { .. } => 2,
        KeyKind::Check { .. } => 3,
    }
}
