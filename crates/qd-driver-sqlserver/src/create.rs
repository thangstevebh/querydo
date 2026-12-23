//! `CREATE TABLE` from the catalog, which keeps none: for View DDL, and for the same table in
//! another schema. Partitions, filegroups, compression, system versioning and permissions are left
//! out.

use std::collections::BTreeMap;

use qd_core::{ColumnInfo, DbKind, Result};
use qd_driver::{
    AfterRows, AfterRowsKind, Cells, KeyScript, KeyTarget, Loses, Session, SharedObject,
    TableFacts, TableScript, read_rows, unexpected,
};
use qd_sql::{TokenKind, tokenize};

use crate::introspect::{bracket, column_type, literal};

/// What an account without `VIEW DEFINITION` is told: the catalog gives it the columns but hides
/// defaults, expressions and checks, and a table made without them would look whole.
pub(crate) const HIDDEN: &str =
    "this account may not see its definition: it needs the VIEW DEFINITION permission";

pub(crate) async fn may_see_definition(session: &mut dyn Session, id: i64) -> Result<bool> {
    let sql = format!(
        "select cast(isnull(has_perms_by_name( \
           quotename(object_schema_name({id})) + N'.' + quotename(object_name({id})), \
           N'OBJECT', N'VIEW DEFINITION'), 0) as bit)"
    );
    match read_rows(session, &sql).await?.into_iter().next() {
        Some(row) => Cells::new(row).bool(),
        None => Ok(false),
    }
}

/// The whole table in one text, as View DDL shows it.
pub(crate) async fn table_ddl(
    session: &mut dyn Session,
    id: i64,
    namespace: &str,
    relation: &str,
) -> Result<String> {
    let table = format!("{}.{}", bracket(namespace), bracket(relation));
    let parts = read_parts(session, id).await?;
    let lines: Vec<String> = parts
        .columns
        .iter()
        .map(|column| column.line(&column.type_name, column.default.as_deref(), false))
        .chain(parts.uniques)
        .chain(parts.keys.iter().map(|key| key.line(&key.namespace)))
        .chain(parts.checks.iter().map(Check::line))
        .collect();
    let mut ddl = format!(
        "-- Rebuilt from the catalog: partitions, filegroups, compression, collations and system \
         versioning are left out.\n\
         create table {table} (\n    {}\n);\n",
        lines.join(",\n    ")
    );
    for index in parts.indexes {
        match index.statement(&table) {
            Ok(sql) => ddl.push_str(&format!("{sql};\n")),
            Err(reason) => ddl.push_str(&format!("-- index {}: {reason}.\n", bracket(&index.name))),
        }
    }
    Ok(ddl)
}

/// `columns` are the table's as the catalog has them.
pub(crate) async fn table_script(
    session: &mut dyn Session,
    id: i64,
    mut columns: Vec<ColumnInfo>,
    namespace: &str,
    relation: &str,
    into: &str,
) -> Result<TableScript> {
    let table = format!("{}.{}", bracket(into), bracket(relation));
    let parts = read_parts(session, id).await?;
    let mut script = TableScript::default();
    let mut lines = Vec::new();
    let mut sequences: Vec<String> = Vec::new();
    for column in &parts.columns {
        if column.period {
            // A plain column of the new table, which has no versions.
            for info in columns.iter_mut().filter(|info| info.name == column.name) {
                info.generated = None;
            }
        }
        let mut type_name = column.type_name.clone();
        if let Some(alias) = &column.alias {
            let own = alias.namespace == namespace;
            let schema = if own { into } else { &alias.namespace };
            type_name = format!("{}.{}", bracket(schema), bracket(&alias.name));
            let object = SharedObject {
                exists: format!(
                    "select 1 from sys.types t join sys.schemas s on s.schema_id = t.schema_id \
                     where s.name = {} and t.name = {}",
                    literal(into),
                    literal(&alias.name)
                ),
                create: format!("create type {type_name} from {}", alias.base),
            };
            if own && !script.shared.contains(&object) {
                script.shared.push(object);
            }
        }
        let default = column.default.as_deref().map(|default| {
            let (default, asked) = with_sequences_in(default, namespace, into);
            sequences.extend(asked);
            default
        });
        lines.push(column.line(&type_name, default.as_deref(), true));
    }
    for name in sequences {
        if let Some(sequence) = read_sequence(session, namespace, &name, into).await?
            && !script.shared.contains(&sequence)
        {
            script.shared.push(sequence);
        }
    }
    lines.extend(parts.uniques);
    for check in &parts.checks {
        if check.trusted {
            lines.push(check.line());
        } else {
            script.after_rows.push(AfterRows {
                kind: AfterRowsKind::Check,
                name: check.name.clone(),
                sql: untrusted(&table, &check.line(), &check.name, check.disabled),
            });
        }
    }
    script.table.push(format!(
        "create table {table} (\n    {}\n)",
        lines.join(",\n    ")
    ));
    script
        .table
        .extend(read_comments(session, id, relation, into).await?);
    for index in parts.indexes {
        match index.statement(&table) {
            Ok(sql) => script.after_rows.push(AfterRows {
                kind: AfterRowsKind::Index,
                name: index.name,
                sql,
            }),
            Err(reason) => script.missing.push((index.name, reason.to_owned())),
        }
    }
    script.foreign_keys = parts
        .keys
        .into_iter()
        .map(|key| {
            let schema = if key.namespace == namespace {
                into
            } else {
                &key.namespace
            };
            let line = key.line(schema);
            KeyScript {
                sql: vec![if key.trusted {
                    format!("alter table {table} with check add {line}")
                } else {
                    untrusted(&table, &line, &key.name, key.disabled)
                }],
                namespace: schema.to_owned(),
                relation: key.relation,
                name: key.name,
            }
        })
        .collect();
    script.columns = columns;
    Ok(script)
}

/// Rows of the source may break a constraint it does not trust, so the new one does not look at
/// them either.
fn untrusted(table: &str, line: &str, name: &str, disabled: bool) -> String {
    let mut sql = format!("alter table {table} with nocheck add {line}");
    if disabled && line.starts_with("constraint ") {
        sql.push_str(&format!(
            "; alter table {table} nocheck constraint {}",
            bracket(name)
        ));
    }
    sql
}

struct Parts {
    columns: Vec<Column>,
    /// The primary key, then unique constraints.
    uniques: Vec<String>,
    keys: Vec<ForeignKey>,
    checks: Vec<Check>,
    indexes: Vec<Index>,
}

struct Column {
    name: String,
    type_name: String,
    alias: Option<Alias>,
    nullable: bool,
    /// Seed and increment.
    identity: Option<(String, String)>,
    computed: Option<String>,
    persisted: bool,
    default_name: Option<String>,
    default: Option<String>,
    /// When other than the database's own.
    collation: Option<String>,
    /// `GENERATED ALWAYS AS ROW START`, `ROW END`.
    period: bool,
}

/// A type made by `CREATE TYPE … FROM`.
struct Alias {
    namespace: String,
    name: String,
    /// The type behind it, with `null` or `not null`.
    base: String,
}

impl Column {
    fn line(&self, type_name: &str, default: Option<&str>, collation: bool) -> String {
        let name = bracket(&self.name);
        let nulls = match (&self.computed, self.nullable) {
            (None, true) => " null",
            (None, false) => " not null",
            // A computed column takes no `null`, and `not null` only when persisted.
            (Some(_), false) if self.persisted => " not null",
            (Some(_), _) => "",
        };
        let mut line = match &self.computed {
            Some(expression) if self.persisted => format!("{name} as {expression} persisted"),
            Some(expression) => format!("{name} as {expression}"),
            None => format!("{name} {type_name}"),
        };
        if let Some(collate) = &self.collation
            && collation
        {
            line.push_str(&format!(" collate {collate}"));
        }
        if let Some((seed, increment)) = &self.identity {
            line.push_str(&format!(" identity({seed},{increment})"));
        }
        if let Some(default) = default {
            line.push_str(&format!(
                " {}default {default}",
                named(self.default_name.as_deref())
            ));
        }
        line.push_str(nulls);
        line
    }
}

struct ForeignKey {
    name: String,
    system_named: bool,
    columns: Vec<String>,
    namespace: String,
    relation: String,
    target_columns: Vec<String>,
    on_delete: String,
    on_update: String,
    trusted: bool,
    disabled: bool,
}

impl ForeignKey {
    fn line(&self, namespace: &str) -> String {
        let mut line = format!(
            "{}foreign key ({}) references {}.{} ({})",
            named((!self.system_named).then_some(self.name.as_str())),
            self.columns.join(", "),
            bracket(namespace),
            bracket(&self.relation),
            self.target_columns.join(", ")
        );
        for (event, action) in [("delete", &self.on_delete), ("update", &self.on_update)] {
            if action != "NO_ACTION" {
                line.push_str(&format!(
                    " on {event} {}",
                    action.replace('_', " ").to_lowercase()
                ));
            }
        }
        line
    }
}

struct Check {
    name: String,
    system_named: bool,
    definition: String,
    trusted: bool,
    disabled: bool,
}

impl Check {
    fn line(&self) -> String {
        format!(
            "{}check {}",
            named((!self.system_named).then_some(self.name.as_str())),
            self.definition
        )
    }
}

struct Index {
    name: String,
    unique: bool,
    /// `clustered`, `nonclustered`, `nonclustered columnstore` …
    kind: String,
    filter: Option<String>,
    columns: Vec<String>,
    included: Vec<String>,
}

impl Index {
    fn statement(&self, table: &str) -> std::result::Result<String, &'static str> {
        if matches!(self.kind.as_str(), "xml" | "spatial") {
            return Err("querydo does not write XML and spatial indexes");
        }
        let unique = if self.unique { "unique " } else { "" };
        let mut sql = format!(
            "create {unique}{} index {} on {table}",
            self.kind,
            bracket(&self.name)
        );
        // A columnstore index has no key: the catalog calls its columns included, and a clustered
        // one holds them all.
        match self.kind.as_str() {
            "clustered columnstore" => {}
            "nonclustered columnstore" => {
                sql.push_str(&format!(" ({})", self.included.join(", ")));
            }
            _ => {
                sql.push_str(&format!(" ({})", self.columns.join(", ")));
                if !self.included.is_empty() {
                    sql.push_str(&format!(" include ({})", self.included.join(", ")));
                }
            }
        }
        if let Some(filter) = &self.filter {
            sql.push_str(&format!(" where {filter}"));
        }
        Ok(sql)
    }
}

async fn read_parts(session: &mut dyn Session, id: i64) -> Result<Parts> {
    Ok(Parts {
        columns: read_columns(session, id).await?,
        uniques: read_uniques(session, id).await?,
        keys: read_keys(session, id).await?,
        checks: read_checks(session, id).await?,
        indexes: read_indexes(session, id).await?,
    })
}

async fn read_columns(session: &mut dyn Session, id: i64) -> Result<Vec<Column>> {
    let sql = format!(
        "select c.name, t.name, c.max_length, c.precision, c.scale, t.is_user_defined, \
           c.is_nullable, cast(ic.seed_value as nvarchar(40)), \
           cast(ic.increment_value as nvarchar(40)), cc.definition, \
           cast(isnull(cc.is_persisted, 0) as bit), \
           d.name, d.definition, cast(isnull(d.is_system_named, 0) as bit), \
           case when c.collation_name <> \
             cast(databasepropertyex(db_name(), 'Collation') as sysname) \
             and t.is_user_defined = 0 and c.is_computed = 0 then c.collation_name end, \
           cast(case when c.generated_always_type <> 0 then 1 else 0 end as bit), \
           schema_name(t.schema_id), b.name, t.max_length, t.precision, t.scale, t.is_nullable \
         from sys.columns c \
         join sys.types t on t.user_type_id = c.user_type_id \
         left join sys.types b on b.user_type_id = t.system_type_id and t.is_user_defined = 1 \
         left join sys.identity_columns ic on ic.object_id = c.object_id \
           and ic.column_id = c.column_id \
         left join sys.computed_columns cc on cc.object_id = c.object_id \
           and cc.column_id = c.column_id \
         left join sys.default_constraints d on d.object_id = c.default_object_id \
         where c.object_id = {id} \
         order by c.column_id"
    );
    let columns = read_rows(session, &sql)
        .await?
        .into_iter()
        .map(|row| {
            let mut cells = Cells::new(row);
            let name = cells.text()?;
            let type_name = cells.text()?;
            let (max_length, precision, scale) = (cells.int()?, cells.int()?, cells.int()?);
            let user_defined = cells.bool()?;
            let nullable = cells.bool()?;
            let identity = cells.optional_text()?.zip(cells.optional_text()?);
            let computed = cells.optional_text()?;
            let persisted = cells.bool()?;
            let default_name = cells.optional_text()?;
            let default = cells.optional_text()?;
            let system_named = cells.bool()?;
            let collation = cells.optional_text()?;
            let period = cells.bool()?;
            let schema = cells.text()?;
            let base = cells.optional_text()?;
            let (length, digits, decimals) = (cells.int()?, cells.int()?, cells.int()?);
            let nulls = cells.optional_bool()?.unwrap_or(true);
            let alias = base.filter(|_| user_defined).map(|base| Alias {
                namespace: schema,
                name: type_name.clone(),
                base: format!(
                    "{}{}",
                    column_type(&base, length, digits, decimals, false),
                    if nulls { " null" } else { " not null" }
                ),
            });
            Ok(Column {
                name,
                type_name: column_type(&type_name, max_length, precision, scale, user_defined),
                alias,
                nullable,
                identity,
                computed,
                persisted,
                default_name: default_name.filter(|_| !system_named),
                default,
                collation,
                period,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    if columns.is_empty() {
        return Err(unexpected("table without columns"));
    }
    Ok(columns)
}

async fn read_uniques(session: &mut dyn Session, id: i64) -> Result<Vec<String>> {
    let sql = format!(
        "select k.name, k.is_system_named, k.type, i.type_desc, c.name, ic.is_descending_key \
         from sys.key_constraints k \
         join sys.indexes i on i.object_id = k.parent_object_id and i.index_id = k.unique_index_id \
         join sys.index_columns ic on ic.object_id = i.object_id and ic.index_id = i.index_id \
         join sys.columns c on c.object_id = ic.object_id and c.column_id = ic.column_id \
         where k.parent_object_id = {id} and ic.is_included_column = 0 \
         order by case k.type when 'PK' then 0 else 1 end, k.name, ic.key_ordinal"
    );
    let mut constraints: Vec<(String, bool, String, Vec<String>)> = Vec::new();
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        let name = cells.text()?;
        let system_named = cells.bool()?;
        let kind = if cells.text()?.trim() == "PK" {
            "primary key"
        } else {
            "unique"
        };
        let clustered = cells.text()?.to_lowercase();
        let column = ordered(&cells.text()?, cells.bool()?);
        match constraints.last_mut() {
            Some((last, _, _, columns)) if *last == name => columns.push(column),
            _ => constraints.push((
                name,
                system_named,
                format!("{kind} {clustered}"),
                vec![column],
            )),
        }
    }
    Ok(constraints
        .into_iter()
        .map(|(name, system_named, kind, columns)| {
            format!(
                "{}{kind} ({})",
                named((!system_named).then_some(name.as_str())),
                columns.join(", ")
            )
        })
        .collect())
}

async fn read_keys(session: &mut dyn Session, id: i64) -> Result<Vec<ForeignKey>> {
    let sql = format!(
        "select f.name, f.is_system_named, pc.name, object_schema_name(f.referenced_object_id), \
           object_name(f.referenced_object_id), rc.name, \
           f.delete_referential_action_desc, f.update_referential_action_desc, \
           f.is_not_trusted, f.is_disabled \
         from sys.foreign_keys f \
         join sys.foreign_key_columns fc on fc.constraint_object_id = f.object_id \
         join sys.columns pc on pc.object_id = fc.parent_object_id \
           and pc.column_id = fc.parent_column_id \
         join sys.columns rc on rc.object_id = fc.referenced_object_id \
           and rc.column_id = fc.referenced_column_id \
         where f.parent_object_id = {id} \
         order by f.name, fc.constraint_column_id"
    );
    let mut keys: Vec<ForeignKey> = Vec::new();
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        let name = cells.text()?;
        let system_named = cells.bool()?;
        let column = bracket(&cells.text()?);
        let namespace = cells.text()?;
        let relation = cells.text()?;
        let target_column = bracket(&cells.text()?);
        let on_delete = cells.text()?;
        let on_update = cells.text()?;
        let trusted = !cells.bool()?;
        let disabled = cells.bool()?;
        match keys.last_mut() {
            Some(key) if key.name == name => {
                key.columns.push(column);
                key.target_columns.push(target_column);
            }
            _ => keys.push(ForeignKey {
                name,
                system_named,
                columns: vec![column],
                namespace,
                relation,
                target_columns: vec![target_column],
                on_delete,
                on_update,
                trusted,
                disabled,
            }),
        }
    }
    Ok(keys)
}

async fn read_checks(session: &mut dyn Session, id: i64) -> Result<Vec<Check>> {
    let sql = format!(
        "select name, is_system_named, definition, is_not_trusted, is_disabled \
         from sys.check_constraints where parent_object_id = {id} order by name"
    );
    read_rows(session, &sql)
        .await?
        .into_iter()
        .map(|row| {
            let mut cells = Cells::new(row);
            Ok(Check {
                name: cells.text()?,
                system_named: cells.bool()?,
                definition: cells.text()?,
                trusted: !cells.bool()?,
                disabled: cells.bool()?,
            })
        })
        .collect()
}

async fn read_indexes(session: &mut dyn Session, id: i64) -> Result<Vec<Index>> {
    let sql = format!(
        "select i.name, i.is_unique, i.type_desc, i.filter_definition, c.name, \
           ic.is_descending_key, ic.is_included_column \
         from sys.indexes i \
         join sys.index_columns ic on ic.object_id = i.object_id and ic.index_id = i.index_id \
         join sys.columns c on c.object_id = ic.object_id and c.column_id = ic.column_id \
         where i.object_id = {id} and i.index_id > 0 and i.is_hypothetical = 0 \
           and i.is_primary_key = 0 and i.is_unique_constraint = 0 \
         order by i.name, ic.is_included_column, ic.key_ordinal, ic.index_column_id"
    );
    let mut indexes: Vec<Index> = Vec::new();
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        let name = cells.text()?;
        let unique = cells.bool()?;
        let kind = cells.text()?.to_lowercase();
        let filter = cells.optional_text()?;
        let column = cells.text()?;
        let descending = cells.bool()?;
        let included = cells.bool()?;
        if indexes.last().is_none_or(|index| index.name != name) {
            indexes.push(Index {
                name,
                unique,
                kind,
                filter,
                columns: Vec::new(),
                included: Vec::new(),
            });
        }
        let Some(index) = indexes.last_mut() else {
            continue;
        };
        if included {
            index.included.push(bracket(&column));
        } else {
            index.columns.push(ordered(&column, descending));
        }
    }
    Ok(indexes)
}

/// The comments, as the statements that put them on the new table.
async fn read_comments(
    session: &mut dyn Session,
    id: i64,
    relation: &str,
    into: &str,
) -> Result<Vec<String>> {
    let sql = format!(
        "select cast(p.value as nvarchar(max)), c.name \
         from sys.extended_properties p \
         left join sys.columns c on c.object_id = p.major_id and c.column_id = p.minor_id \
         where p.class = 1 and p.major_id = {id} and p.name = N'MS_Description' \
           and (p.minor_id = 0 or c.name is not null) \
         order by p.minor_id"
    );
    let mut statements = Vec::new();
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        let Some(text) = cells.optional_text()? else {
            continue;
        };
        let column = cells
            .optional_text()?
            .map(|column| format!(", N'COLUMN', {}", literal(&column)))
            .unwrap_or_default();
        statements.push(format!(
            "exec sys.sp_addextendedproperty N'MS_Description', {}, \
             N'SCHEMA', {}, N'TABLE', {}{column}",
            literal(&text),
            literal(into),
            literal(relation)
        ));
    }
    Ok(statements)
}

/// A default with the sequences it asks in `from` moved to `into`, and their names.
fn with_sequences_in(default: &str, from: &str, into: &str) -> (String, Vec<String>) {
    let tokens: Vec<_> = tokenize(default, DbKind::SqlServer)
        .into_iter()
        .filter(|token| !token.kind.is_trivia())
        .collect();
    let text = |at: usize| {
        tokens
            .get(at)
            .map_or("", |token| &default[token.range.clone()])
    };
    let mut out = String::new();
    let mut copied = 0;
    let mut names = Vec::new();
    for at in 0..tokens.len() {
        let asks = ["NEXT", "VALUE", "FOR"]
            .iter()
            .enumerate()
            .all(|(n, word)| text(at + n).eq_ignore_ascii_case(word))
            && tokens[at].kind == TokenKind::Word;
        if !asks || text(at + 4) != "." || unbracketed(text(at + 3)) != from {
            continue;
        }
        names.push(unbracketed(text(at + 5)));
        out.push_str(&default[copied..tokens[at + 3].range.start]);
        out.push_str(&bracket(into));
        copied = tokens[at + 3].range.end;
    }
    out.push_str(&default[copied..]);
    (out, names)
}

fn unbracketed(name: &str) -> String {
    name.strip_prefix('[')
        .and_then(|name| name.strip_suffix(']'))
        .map_or_else(|| name.to_owned(), |name| name.replace("]]", "]"))
}

/// A sequence that goes on from where the source's is, as other tables may have taken numbers.
async fn read_sequence(
    session: &mut dyn Session,
    namespace: &str,
    name: &str,
    into: &str,
) -> Result<Option<SharedObject>> {
    let number = |column: &str| format!("cast({column} as nvarchar(40))");
    let sql = format!(
        "select t.name, q.precision, {start}, {increment}, {least}, {most}, q.is_cycling, \
           q.is_cached, q.cache_size \
         from sys.sequences q \
         join sys.schemas s on s.schema_id = q.schema_id \
         join sys.types t on t.user_type_id = q.system_type_id \
         cross apply (select cast(q.last_used_value as decimal(38,0)) \
           + cast(q.increment as decimal(38,0)) as next) n \
         where s.name = {} and q.name = {}",
        literal(namespace),
        literal(name),
        start = "cast(case when n.next between cast(q.minimum_value as decimal(38,0)) \
                 and cast(q.maximum_value as decimal(38,0)) then n.next \
                 else cast(q.start_value as decimal(38,0)) end as nvarchar(40))",
        increment = number("q.increment"),
        least = number("q.minimum_value"),
        most = number("q.maximum_value"),
    );
    let Some(row) = read_rows(session, &sql).await?.into_iter().next() else {
        return Ok(None);
    };
    let mut cells = Cells::new(row);
    let type_name = cells.text()?;
    let precision = cells.int()?;
    let type_name = column_type(&type_name, 0, precision, 0, false);
    let (start, increment) = (cells.text()?, cells.text()?);
    let (least, most) = (cells.text()?, cells.text()?);
    let cycle = if cells.bool()? { "cycle" } else { "no cycle" };
    let cached = cells.bool()?;
    let cache = match (cached, cells.optional_int()?) {
        (false, _) => "no cache".to_owned(),
        (true, Some(size)) if size > 0 => format!("cache {size}"),
        (true, _) => "cache".to_owned(),
    };
    Ok(Some(SharedObject {
        exists: format!(
            "select 1 from sys.objects o join sys.schemas s on s.schema_id = o.schema_id \
             where s.name = {} and o.name = {}",
            literal(into),
            literal(name)
        ),
        create: format!(
            "create sequence {}.{} as {type_name} start with {start} increment by {increment} \
             minvalue {least} maxvalue {most} {cycle} {cache}",
            bracket(into),
            bracket(name)
        ),
    }))
}

pub(crate) async fn table_facts(
    session: &mut dyn Session,
    namespace: &str,
) -> Result<BTreeMap<String, TableFacts>> {
    let mut facts: BTreeMap<String, TableFacts> = BTreeMap::new();
    let schema = literal(namespace);
    let sql = format!(
        "select s.name, object_name(f.parent_object_id), f.name, \
           object_schema_name(f.referenced_object_id), object_name(f.referenced_object_id) \
         from sys.foreign_keys f join sys.schemas s on s.schema_id = f.schema_id \
         where s.name = {schema} \
         order by object_name(f.parent_object_id), f.name"
    );
    for row in read_rows(session, &sql).await? {
        let mut cells = Cells::new(row);
        if cells.text()? != namespace {
            continue;
        }
        let relation = cells.text()?;
        let key = KeyTarget {
            name: cells.text()?,
            namespace: cells.text()?,
            relation: cells.text()?,
        };
        facts.entry(relation).or_default().foreign_keys.push(key);
    }
    let sql = "select cast(case when col_length('sys.tables', 'is_node') is null \
                 then 0 else 1 end as bit)";
    let graph = match read_rows(session, sql).await?.into_iter().next() {
        Some(row) => Cells::new(row).bool()?,
        None => false,
    };
    for row in read_rows(session, &facts_sql(&schema, graph)).await? {
        let mut cells = Cells::new(row);
        if cells.text()? != namespace {
            continue;
        }
        let relation = cells.text()?;
        let seen = cells.bool()?;
        let versions = cells.bool()?;
        let graph = cells.bool()?;
        let partitions = cells.bool()?;
        let refused = if !seen {
            Some(HIDDEN.to_owned())
        } else if graph {
            Some("it is a graph table".to_owned())
        } else {
            None
        };
        let loses = if versions {
            Some(Loses::Versions)
        } else {
            partitions.then_some(Loses::Partitions)
        };
        if refused.is_some() || loses.is_some() {
            let facts = facts.entry(relation).or_default();
            facts.refused = refused;
            facts.loses = loses;
        }
    }
    Ok(facts)
}

/// `graph`: the server has graph tables. They came with SQL Server 2017, and an older server
/// refuses a query that names `is_node`; Azure SQL Database has them under version 12.
fn facts_sql(schema: &str, graph: bool) -> String {
    let graph = match graph {
        true => "case when t.is_node = 1 or t.is_edge = 1 then 1 else 0 end",
        false => "0",
    };
    format!(
        "select s.name, t.name, \
           cast(isnull(has_perms_by_name(quotename(s.name) + N'.' + quotename(t.name), \
             N'OBJECT', N'VIEW DEFINITION'), 0) as bit) as seen, \
           cast(case when t.temporal_type = 2 then 1 else 0 end as bit), \
           cast({graph} as bit), \
           cast(case when exists (select 1 from sys.partitions p \
             where p.object_id = t.object_id and p.partition_number > 1) then 1 else 0 end as bit) \
         from sys.tables t join sys.schemas s on s.schema_id = t.schema_id \
         where s.name = {schema}"
    )
}

/// `constraint [name] `, or nothing for a name the server made up: running the DDL again lets
/// it make up another, as the first time.
fn named(name: Option<&str>) -> String {
    name.map(|name| format!("constraint {} ", bracket(name)))
        .unwrap_or_default()
}

fn ordered(column: &str, descending: bool) -> String {
    if descending {
        format!("{} desc", bracket(column))
    } else {
        bracket(column)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_without_graph_tables_is_not_asked_about_them() {
        let older = facts_sql("N'dbo'", false);
        assert!(
            !older.contains("is_node") && !older.contains("is_edge"),
            "{older}"
        );
        assert!(older.contains("cast(0 as bit)"), "{older}");
        let newer = facts_sql("N'dbo'", true);
        assert!(newer.contains("t.is_node = 1 or t.is_edge = 1"), "{newer}");
        assert_eq!(older.matches(" as bit)").count(), 4);
        assert_eq!(newer.matches(" as bit)").count(), 4);
    }

    #[test]
    fn a_descending_column_says_so() {
        assert_eq!(ordered("x", true), "[x] desc");
        assert_eq!(ordered("x", false), "[x]");
    }

    #[test]
    fn a_default_asks_the_sequence_of_the_new_schema() {
        let cases = [
            (
                "(NEXT VALUE FOR [my ]]app].[ids])",
                "(NEXT VALUE FOR [dev].[ids])",
                vec!["ids"],
            ),
            (
                "('NEXT VALUE FOR [my ]]app].[ids]')",
                "('NEXT VALUE FOR [my ]]app].[ids]')",
                vec![],
            ),
            (
                "(NEXT VALUE FOR [dbo].[ids])",
                "(NEXT VALUE FOR [dbo].[ids])",
                vec![],
            ),
            (
                "(concat('[my ]]app].', NEXT VALUE FOR [my ]]app].[a]]b]))",
                "(concat('[my ]]app].', NEXT VALUE FOR [dev].[a]]b]))",
                vec!["a]b"],
            ),
            ("(getdate())", "(getdate())", vec![]),
        ];
        for (default, moved, names) in cases {
            let (out, found) = with_sequences_in(default, "my ]app", "dev");
            assert_eq!(out, moved);
            assert_eq!(found, names);
        }
    }

    #[test]
    fn indexes_by_kind() {
        let index = |kind: &str, columns: &[&str], included: &[&str]| Index {
            name: "i".to_owned(),
            unique: false,
            kind: kind.to_owned(),
            filter: None,
            columns: columns.iter().map(|c| bracket(c)).collect(),
            included: included.iter().map(|c| bracket(c)).collect(),
        };
        let cases = [
            (
                index("nonclustered", &["a"], &["b", "c"]),
                Ok("create nonclustered index [i] on t ([a]) include ([b], [c])"),
            ),
            (
                index("clustered columnstore", &[], &["a", "b"]),
                Ok("create clustered columnstore index [i] on t"),
            ),
            (
                index("nonclustered columnstore", &[], &["a", "b"]),
                Ok("create nonclustered columnstore index [i] on t ([a], [b])"),
            ),
            (
                index("xml", &["a"], &[]),
                Err("querydo does not write XML and spatial indexes"),
            ),
        ];
        for (index, sql) in cases {
            assert_eq!(index.statement("t"), sql.map(str::to_owned));
        }
    }
}
