//! Metadata from `pg_catalog`, read with the session's own statements. Names reach the server as
//! literals from `qd_sql::quote_literal`; the identifiers in DDL are quoted by the server
//! (`quote_ident`).

use std::collections::BTreeMap;
use std::fmt::Write as _;

use qd_core::{
    AutoKind, ColumnInfo, DbKind, Deferrable, FkAction, Generated, IndexInfo, KeyInfo, KeyKind,
    Namespace, Reference, Relation, RelationColumn, RelationDetails, RelationKind,
    RelationProperties, Result, TableSize, TriggerEvent, TriggerInfo, TriggerTiming,
};
use qd_driver::{
    BoxFuture, Cells, Introspector, Session, TableFacts, TableScript, read_rows, unexpected,
};

use crate::create;

pub(crate) struct PgIntrospector;

const KINDS: &str = "('r', 'p', 'v', 'm', 'f')";

const DDL_HEADER: &str = "-- Built by querydo from the PostgreSQL catalog.\n\
     -- Not included: triggers, privileges, owner, partitions, inheritance, WITH options, \
     tablespace.\n";

impl Introspector for PgIntrospector {
    fn namespaces<'a>(
        &'a self,
        session: &'a mut dyn Session,
    ) -> BoxFuture<'a, Result<Vec<Namespace>>> {
        Box::pin(async move {
            let sql = "select n.nspname::text, \
                        coalesce(n.nspname = (pg_catalog.current_schemas(false))[1], false) \
                 from pg_catalog.pg_namespace n \
                 where n.nspname !~ '^pg_' and n.nspname <> 'information_schema' \
                 order by n.nspname";
            read_rows(session, sql)
                .await?
                .into_iter()
                .map(|row| {
                    let mut cells = Cells::new(row);
                    Ok(Namespace {
                        name: cells.text()?,
                        is_default: cells.bool()?,
                    })
                })
                .collect()
        })
    }

    fn relations<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Relation>>> {
        Box::pin(async move {
            let sql = format!(
                "select c.relname::text, c.relkind::text, d.description \
                 from pg_catalog.pg_class c \
                 left join pg_catalog.pg_description d on d.objoid = c.oid \
                   and d.classoid = 'pg_catalog.pg_class'::pg_catalog.regclass and d.objsubid = 0 \
                 where c.relnamespace = {} and c.relkind in {KINDS} and not c.relispartition \
                 order by c.relname",
                namespace_oid(namespace)
            );
            read_rows(session, &sql)
                .await?
                .into_iter()
                .map(|row| {
                    let mut cells = Cells::new(row);
                    Ok(Relation {
                        name: cells.text()?,
                        kind: relation_kind(&cells.text()?)?,
                        comment: cells.optional_text()?,
                    })
                })
                .collect()
        })
    }

    fn columns<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relations: &'a [&'a str],
    ) -> BoxFuture<'a, Result<BTreeMap<String, Vec<ColumnInfo>>>> {
        Box::pin(async move {
            let mut out: BTreeMap<String, Vec<ColumnInfo>> = BTreeMap::new();
            if relations.is_empty() {
                return Ok(out);
            }
            let names: Vec<String> = relations.iter().map(|name| literal(name)).collect();
            let filter = format!(
                "c.relnamespace = {} and c.relname in ({}) and c.relkind in {KINDS}",
                namespace_oid(namespace),
                names.join(", ")
            );
            for column in read_columns(session, &filter).await? {
                out.entry(column.relation.clone())
                    .or_default()
                    .push(column.info());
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
            let Some(oid) = find(session, namespace, relation).await? else {
                return Ok(None);
            };
            let columns = read_columns(session, &format!("c.oid = {oid}")).await?;
            let indexes = read_indexes(session, oid).await?;
            let major = major(session);
            let constraints = read_constraints(session, oid, major).await?;
            Ok(Some(RelationDetails {
                columns: columns.iter().map(ColumnRow::info).collect(),
                indexes: indexes.into_iter().map(|index| index.info).collect(),
                keys: constraints
                    .into_iter()
                    .filter_map(|constraint| constraint.key)
                    .collect(),
            }))
        })
    }

    fn origins<'a>(
        &'a self,
        session: &'a mut dyn Session,
        columns: &'a [(u32, i16)],
    ) -> BoxFuture<'a, Result<Vec<Option<RelationColumn>>>> {
        Box::pin(async move {
            if columns.is_empty() {
                return Ok(Vec::new());
            }
            let mut pairs = String::new();
            for (index, (table, column)) in columns.iter().enumerate() {
                if index > 0 {
                    pairs.push_str(", ");
                }
                let _ = write!(
                    pairs,
                    "({table}::pg_catalog.oid, {column}::pg_catalog.int2)"
                );
            }
            let sql = format!(
                "select c.oid::pg_catalog.int8, a.attnum::pg_catalog.int4, n.nspname::text, \
                   c.relname::text, c.relkind::text, a.attname::text \
                 from pg_catalog.pg_attribute a \
                 join pg_catalog.pg_class c on c.oid = a.attrelid \
                 join pg_catalog.pg_namespace n on n.oid = c.relnamespace \
                 where (a.attrelid, a.attnum) in ({pairs}) and not a.attisdropped \
                   and c.relkind in {KINDS}"
            );
            let mut found = BTreeMap::new();
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                let table = u32::try_from(cells.int()?).map_err(|_| unexpected("an oid"))?;
                let column =
                    i16::try_from(cells.int()?).map_err(|_| unexpected("an attribute number"))?;
                let origin = RelationColumn {
                    namespace: cells.text()?,
                    relation: cells.text()?,
                    kind: relation_kind(&cells.text()?)?,
                    column: cells.text()?,
                };
                found.insert((table, column), origin);
            }
            Ok(columns
                .iter()
                .map(|pair| found.get(pair).cloned())
                .collect())
        })
    }

    fn ddl<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            let Some(head) = read_head(session, namespace, relation).await? else {
                return Ok(None);
            };
            let oid = head.oid;
            let columns = read_columns(session, &format!("c.oid = {oid}")).await?;
            let indexes = read_indexes(session, oid).await?;
            let major = major(session);
            let constraints = match head.kind {
                RelationKind::View | RelationKind::MaterializedView => Vec::new(),
                _ => read_constraints(session, oid, major).await?,
            };
            Ok(Some(ddl(&head, &columns, &indexes, &constraints)))
        })
    }

    fn create_table<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
        into: &'a str,
    ) -> BoxFuture<'a, Result<Option<TableScript>>> {
        Box::pin(create::create_table(session, namespace, relation, into))
    }

    fn table_facts<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
    ) -> BoxFuture<'a, Result<BTreeMap<String, TableFacts>>> {
        Box::pin(create::table_facts(session, namespace))
    }

    fn references<'a>(
        &'a self,
        session: &'a mut dyn Session,
        namespace: &'a str,
        relation: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<Reference>>>> {
        Box::pin(async move {
            let Some(oid) = find(session, namespace, relation).await? else {
                return Ok(None);
            };
            // A key on a partitioned table repeats on each partition, with a parent.
            let sql = format!(
                "select con.conname::text, n.nspname::text, c.relname::text, {}, {}, \
                   con.confdeltype::text, con.confupdtype::text \
                 from pg_catalog.pg_constraint con \
                 join pg_catalog.pg_class c on c.oid = con.conrelid \
                 join pg_catalog.pg_namespace n on n.oid = c.relnamespace \
                 where con.confrelid = {oid} and con.contype = 'f' and con.conparentid = 0",
                key_columns("conkey", "conrelid"),
                key_columns("confkey", "confrelid"),
            );
            let mut references = read_rows(session, &sql)
                .await?
                .into_iter()
                .map(|row| {
                    let mut cells = Cells::new(row);
                    Ok(Reference {
                        name: Some(cells.text()?),
                        namespace: cells.text()?,
                        relation: cells.text()?,
                        columns: cells.texts()?,
                        referenced: cells.texts()?,
                        on_delete: Some(action(&cells.text()?)?),
                        on_update: Some(action(&cells.text()?)?),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            references.sort_by(|a, b| {
                (&a.namespace, &a.relation, &a.name).cmp(&(&b.namespace, &b.relation, &b.name))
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
            let Some(oid) = find(session, namespace, relation).await? else {
                return Ok(None);
            };
            let sql = format!(
                "select t.tgname::text, t.tgtype::pg_catalog.int4, t.tgenabled::text, \
                   pg_catalog.pg_get_triggerdef(t.oid, true), \
                   pn.nspname::text || '.' || p.proname::text \
                 from pg_catalog.pg_trigger t \
                 join pg_catalog.pg_proc p on p.oid = t.tgfoid \
                 join pg_catalog.pg_namespace pn on pn.oid = p.pronamespace \
                 where t.tgrelid = {oid} and not t.tgisinternal"
            );
            let mut triggers = read_rows(session, &sql)
                .await?
                .into_iter()
                .map(|row| {
                    let mut cells = Cells::new(row);
                    let name = cells.text()?;
                    let tgtype = cells.int()?;
                    let enabled = cells.text()? != "D";
                    Ok(TriggerInfo {
                        name,
                        timing: trigger_timing(tgtype),
                        events: trigger_events(tgtype),
                        row_level: tgtype & 1 != 0,
                        enabled,
                        definition: cells.optional_text()?,
                        function: cells.optional_text()?,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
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
            let Some(oid) = find(session, namespace, relation).await? else {
                return Ok(None);
            };
            let sql = format!(
                "select case when c.reltuples >= 0 and c.relkind in ('r', 'm') \
                     then c.reltuples::pg_catalog.int8 end, \
                   {}, {}, {}, d.description, pg_catalog.pg_get_userbyid(c.relowner)::text, \
                   ts.spcname::text, c.relpersistence = 'u', c.relrowsecurity, \
                   c.relforcerowsecurity, \
                   case when c.relkind = 'p' then pg_catalog.pg_get_partkeydef(c.oid) end \
                 from pg_catalog.pg_class c \
                 left join pg_catalog.pg_tablespace ts on ts.oid = c.reltablespace \
                 left join pg_catalog.pg_description d on d.objoid = c.oid \
                   and d.classoid = 'pg_catalog.pg_class'::pg_catalog.regclass \
                   and d.objsubid = 0 \
                 where c.oid = {oid}",
                size("pg_total_relation_size"),
                size("pg_table_size"),
                size("pg_indexes_size"),
            );
            let Some(row) = read_rows(session, &sql).await?.pop() else {
                return Ok(None);
            };
            let mut cells = Cells::new(row);
            let mut properties = RelationProperties {
                estimated_rows: unsigned(cells.optional_int()?),
                total_bytes: unsigned(cells.optional_int()?),
                data_bytes: unsigned(cells.optional_int()?),
                index_bytes: unsigned(cells.optional_int()?),
                comment: cells.optional_text()?,
                ..RelationProperties::default()
            };
            let extra = &mut properties.extra;
            extra.push(("Owner".to_owned(), cells.text()?));
            if let Some(tablespace) = cells.optional_text()? {
                extra.push(("Tablespace".to_owned(), tablespace));
            }
            if cells.bool()? {
                extra.push(("Unlogged".to_owned(), "Yes".to_owned()));
            }
            let (row_security, forced) = (cells.bool()?, cells.bool()?);
            if row_security {
                let value = if forced { "Forced" } else { "On" };
                extra.push(("Row security".to_owned(), value.to_owned()));
            }
            if let Some(key) = cells.optional_text()? {
                extra.push(("Partitioned by".to_owned(), key));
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
            // The size functions take a lock on each table, so a table under `ALTER TABLE` would
            // hold up the whole read: tables with a strong lock taken or asked for are left out,
            // and the lock timeout covers one taken after. It is local to the transaction, which on
            // the metadata session, in autocommit, is this statement.
            let sql = format!(
                "with timeout as materialized \
                   (select pg_catalog.set_config('lock_timeout', '{LOCK_TIMEOUT_MS}', true)), \
                 locked as materialized (select l.relation from pg_catalog.pg_locks l \
                   where l.locktype = 'relation' and l.mode = 'AccessExclusiveLock' \
                     and l.database = (select d.oid from pg_catalog.pg_database d \
                       where d.datname = pg_catalog.current_database())) \
                 select c.relname::text, {}, {}, {} \
                 from timeout, pg_catalog.pg_class c \
                 where c.relnamespace = {} and c.relkind in ('r', 'p', 'm') \
                   and not c.relispartition \
                   and not exists (select 1 from locked k where k.relation = c.oid \
                     or k.relation = c.reltoastrelid \
                     or k.relation in (select i.indexrelid from pg_catalog.pg_index i \
                       where i.indrelid = c.oid) \
                     or (c.relkind = 'p' and k.relation in \
                       (select p.relid from pg_catalog.pg_partition_tree(c.oid) p)))",
                size("pg_total_relation_size"),
                size("pg_table_size"),
                size("pg_indexes_size"),
                namespace_oid(namespace),
            );
            let mut sizes = BTreeMap::new();
            for row in read_rows(session, &sql).await? {
                let mut cells = Cells::new(row);
                let name = cells.text()?;
                let (total, data, index) = (
                    unsigned(cells.optional_int()?),
                    unsigned(cells.optional_int()?),
                    unsigned(cells.optional_int()?),
                );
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

/// How long [`Introspector::table_sizes`] waits for the lock of one table.
const LOCK_TIMEOUT_MS: u32 = 1_000;

/// `pg_catalog.{function}` of relation `c`: a partitioned table keeps no rows of its own, so its
/// partitions add up; other kinds have none.
fn size(function: &str) -> String {
    format!(
        "case when c.relkind in ('r', 'm', 't') then pg_catalog.{function}(c.oid) \
           when c.relkind = 'p' then \
             (select pg_catalog.sum(pg_catalog.{function}(p.relid))::pg_catalog.int8 \
              from pg_catalog.pg_partition_tree(c.oid) p) end"
    )
}

/// `13` of `13.22`, `18` of `18.1 (Debian …)`; 0 when the version does not start with digits.
pub(crate) fn major(session: &dyn Session) -> u32 {
    let digits: String = session
        .server()
        .version
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().unwrap_or(0)
}

fn unsigned(value: Option<i64>) -> Option<u64> {
    value.and_then(|value| u64::try_from(value).ok())
}

/// The names of the columns `con.{keys}` lists, of the relation `con.{relation}`, in key order.
fn key_columns(keys: &str, relation: &str) -> String {
    format!(
        "array(select a.attname::text \
               from pg_catalog.unnest(con.{keys}) with ordinality k(num, ord) \
               join pg_catalog.pg_attribute a on a.attrelid = con.{relation} \
                 and a.attnum = k.num \
               order by k.ord)"
    )
}

fn action(code: &str) -> Result<FkAction> {
    Ok(match code {
        "a" => FkAction::NoAction,
        "r" => FkAction::Restrict,
        "c" => FkAction::Cascade,
        "n" => FkAction::SetNull,
        "d" => FkAction::SetDefault,
        _ => return Err(unexpected("a foreign key action")),
    })
}

/// The bits of `pg_trigger.tgtype` (`TRIGGER_TYPE_*` of PostgreSQL's `pg_trigger.h`).
fn trigger_timing(tgtype: i64) -> TriggerTiming {
    if tgtype & 64 != 0 {
        TriggerTiming::InsteadOf
    } else if tgtype & 2 != 0 {
        TriggerTiming::Before
    } else {
        TriggerTiming::After
    }
}

fn trigger_events(tgtype: i64) -> Vec<TriggerEvent> {
    [
        (4, TriggerEvent::Insert),
        (16, TriggerEvent::Update),
        (8, TriggerEvent::Delete),
        (32, TriggerEvent::Truncate),
    ]
    .into_iter()
    .filter(|(bit, _)| tgtype & bit != 0)
    .map(|(_, event)| event)
    .collect()
}

pub(crate) fn literal(text: &str) -> String {
    qd_sql::quote_literal(text, DbKind::Postgres)
}

pub(crate) fn namespace_oid(namespace: &str) -> String {
    format!(
        "(select n.oid from pg_catalog.pg_namespace n where n.nspname = {})",
        literal(namespace)
    )
}

fn relation_kind(relkind: &str) -> Result<RelationKind> {
    Ok(match relkind {
        "r" | "p" => RelationKind::Table,
        "v" => RelationKind::View,
        "m" => RelationKind::MaterializedView,
        "f" => RelationKind::ForeignTable,
        _ => return Err(unexpected("relkind")),
    })
}

async fn find(session: &mut dyn Session, namespace: &str, relation: &str) -> Result<Option<i64>> {
    let sql = format!(
        "select c.oid from pg_catalog.pg_class c \
         where c.relnamespace = {} and c.relname = {} and c.relkind in {KINDS}",
        namespace_oid(namespace),
        literal(relation)
    );
    match read_rows(session, &sql).await?.pop() {
        Some(row) => Ok(Some(Cells::new(row).int()?)),
        None => Ok(None),
    }
}

pub(crate) struct ColumnRow {
    relation: String,
    pub(crate) name: String,
    type_name: String,
    not_null: bool,
    /// The default, or the expression of a generated column.
    expression: Option<String>,
    /// `a` (always), `d` (by default) or empty.
    identity: String,
    /// `s` (stored), `v` (virtual, PostgreSQL 18) or empty.
    generated: String,
    comment: Option<String>,
    quoted: String,
    /// Quoted, for the DDL.
    collation: Option<String>,
    primary_key: bool,
    length: Option<i64>,
    precision: Option<i64>,
    scale: Option<i64>,
    /// As the catalog spells it, when other than the type's default.
    collation_name: Option<String>,
}

impl ColumnRow {
    pub(crate) fn info(&self) -> ColumnInfo {
        let plain = self.identity.is_empty() && self.generated.is_empty();
        let auto = match self.identity.as_str() {
            "a" => Some(AutoKind::Identity { always: true }),
            "d" => Some(AutoKind::Identity { always: false }),
            _ if plain
                && self
                    .expression
                    .as_deref()
                    .is_some_and(|default| default.starts_with("nextval(")) =>
            {
                Some(AutoKind::Serial)
            }
            _ => None,
        };
        let generated = match self.generated.as_str() {
            "" => None,
            kind => Some(Generated {
                expression: self.expression.clone(),
                stored: kind == "s",
            }),
        };
        ColumnInfo {
            name: self.name.clone(),
            type_name: self.type_name.clone(),
            nullable: !self.not_null,
            default: self.expression.clone().filter(|_| plain),
            comment: self.comment.clone(),
            primary_key: self.primary_key,
            length: self.length.and_then(|n| u32::try_from(n).ok()),
            precision: self.precision.and_then(|n| u32::try_from(n).ok()),
            scale: self.scale.and_then(|n| i32::try_from(n).ok()),
            auto,
            generated,
            collation: self.collation_name.clone(),
        }
    }
}

/// `information_schema`'s own functions over the column's base type and modifier, so a domain
/// reads as the type under it.
fn type_size(function: &str) -> String {
    format!(
        "information_schema.{function}(information_schema._pg_truetypid(a.*, t.*), \
           information_schema._pg_truetypmod(a.*, t.*))"
    )
}

pub(crate) async fn read_columns(
    session: &mut dyn Session,
    filter: &str,
) -> Result<Vec<ColumnRow>> {
    let sql = format!(
        "select c.relname::text, a.attname::text, \
           pg_catalog.format_type(a.atttypid, a.atttypmod), a.attnotnull, \
           pg_catalog.pg_get_expr(ad.adbin, ad.adrelid), a.attidentity::text, \
           a.attgenerated::text, d.description, pg_catalog.quote_ident(a.attname), \
           case when a.attcollation <> t.typcollation then \
             pg_catalog.quote_ident(cn.nspname) || '.' || pg_catalog.quote_ident(co.collname) \
           end, \
           exists (select 1 from pg_catalog.pg_constraint pk \
                   where pk.conrelid = a.attrelid and pk.contype = 'p' \
                     and a.attnum = any(pk.conkey)), \
           {length}, \
           case when information_schema._pg_truetypid(a.*, t.*) \
             = 'pg_catalog.numeric'::pg_catalog.regtype then {precision} end, \
           case when information_schema._pg_truetypid(a.*, t.*) \
             = 'pg_catalog.numeric'::pg_catalog.regtype then {scale} end, \
           case when a.attcollation <> t.typcollation then co.collname::text end \
         from pg_catalog.pg_attribute a \
         join pg_catalog.pg_class c on c.oid = a.attrelid \
         join pg_catalog.pg_type t on t.oid = a.atttypid \
         left join pg_catalog.pg_collation co on co.oid = a.attcollation \
         left join pg_catalog.pg_namespace cn on cn.oid = co.collnamespace \
         left join pg_catalog.pg_attrdef ad on ad.adrelid = a.attrelid and ad.adnum = a.attnum \
         left join pg_catalog.pg_description d on d.objoid = a.attrelid \
           and d.classoid = 'pg_catalog.pg_class'::pg_catalog.regclass \
           and d.objsubid = a.attnum \
         where {filter} and a.attnum > 0 and not a.attisdropped \
         order by c.relname, a.attnum",
        length = type_size("_pg_char_max_length"),
        precision = type_size("_pg_numeric_precision"),
        scale = type_size("_pg_numeric_scale"),
    );
    read_rows(session, &sql)
        .await?
        .into_iter()
        .map(|row| {
            let mut cells = Cells::new(row);
            Ok(ColumnRow {
                relation: cells.text()?,
                name: cells.text()?,
                type_name: cells.text()?,
                not_null: cells.bool()?,
                expression: cells.optional_text()?,
                identity: cells.text()?,
                generated: cells.text()?,
                comment: cells.optional_text()?,
                quoted: cells.text()?,
                collation: cells.optional_text()?,
                primary_key: cells.bool()?,
                length: cells.optional_int()?,
                precision: cells.optional_int()?,
                scale: cells.optional_int()?,
                collation_name: cells.optional_text()?,
            })
        })
        .collect()
}

pub(crate) struct IndexRow {
    pub(crate) info: IndexInfo,
    /// `CREATE INDEX …` as the server writes it.
    definition: String,
    /// The same, without the schema of a table the search path finds.
    pub(crate) definition_in_path: String,
    /// Backs a primary key, unique or exclusion constraint, so the constraint creates it.
    pub(crate) from_constraint: bool,
}

pub(crate) async fn read_indexes(session: &mut dyn Session, oid: i64) -> Result<Vec<IndexRow>> {
    let sql = format!(
        "select ic.relname::text, i.indisunique, i.indisprimary, \
           array(select pg_catalog.pg_get_indexdef(i.indexrelid, k, true) \
                 from pg_catalog.generate_series(1, i.indnkeyatts) k order by k), \
           pg_catalog.pg_get_indexdef(i.indexrelid), \
           pg_catalog.pg_get_indexdef(i.indexrelid, 0, true), \
           exists (select 1 from pg_catalog.pg_constraint con \
                   where con.conindid = i.indexrelid and con.conrelid = i.indrelid \
                     and con.contype in ('p', 'u', 'x')), \
           am.amname::text, \
           array(select (i.indoption[k - 1]::pg_catalog.int4 & 1) = 1 \
                 from pg_catalog.generate_series(1, i.indnkeyatts) k order by k), \
           array(select pg_catalog.pg_get_indexdef(i.indexrelid, k, true) \
                 from pg_catalog.generate_series(i.indnkeyatts + 1, i.indnatts) k order by k), \
           pg_catalog.pg_get_expr(i.indpred, i.indrelid, true), i.indisvalid \
         from pg_catalog.pg_index i \
         join pg_catalog.pg_class ic on ic.oid = i.indexrelid \
         join pg_catalog.pg_am am on am.oid = ic.relam \
         where i.indrelid = {oid} \
         order by not i.indisprimary, ic.relname"
    );
    read_rows(session, &sql)
        .await?
        .into_iter()
        .map(|row| {
            let mut cells = Cells::new(row);
            let name = cells.text()?;
            let unique = cells.bool()?;
            let primary = cells.bool()?;
            let columns = cells.texts()?;
            let definition = cells.text()?;
            let definition_in_path = cells.text()?;
            let from_constraint = cells.bool()?;
            Ok(IndexRow {
                info: IndexInfo {
                    name,
                    columns,
                    unique,
                    primary,
                    method: cells.optional_text()?,
                    descending: cells.bools()?,
                    include: cells.texts()?,
                    predicate: cells.optional_text()?,
                    usable: cells.bool()?,
                },
                definition,
                definition_in_path,
                from_constraint,
            })
        })
        .collect()
}

pub(crate) struct ConstraintRow {
    pub(crate) name: String,
    /// `pg_constraint.contype`.
    pub(crate) contype: String,
    /// `None` for an exclusion constraint, which only the DDL shows.
    key: Option<KeyInfo>,
    /// `CONSTRAINT name …` for the DDL.
    pub(crate) definition: String,
    /// Every row already there was checked against it.
    pub(crate) validated: bool,
}

pub(crate) async fn read_constraints(
    session: &mut dyn Session,
    oid: i64,
    major: u32,
) -> Result<Vec<ConstraintRow>> {
    // PostgreSQL 18 can keep a foreign key or a check it does not enforce.
    let enforced = if major >= 18 {
        "con.conenforced"
    } else {
        "true"
    };
    let sql = format!(
        "select con.conname::text, con.contype::text, {}, fn.nspname::text, fc.relname::text, \
           {}, case when con.contype = 'c' then \
             pg_catalog.pg_get_expr(con.conbin, con.conrelid, true) end, \
           'CONSTRAINT ' || pg_catalog.quote_ident(con.conname) || ' ' \
             || pg_catalog.pg_get_constraintdef(con.oid, true), \
           con.confdeltype::text, con.confupdtype::text, con.condeferrable, con.condeferred, \
           {enforced}, con.convalidated \
         from pg_catalog.pg_constraint con \
         left join pg_catalog.pg_class fc on fc.oid = con.confrelid \
         left join pg_catalog.pg_namespace fn on fn.oid = fc.relnamespace \
         where con.conrelid = {oid} and con.contype in ('p', 'u', 'f', 'c', 'x') \
         order by case con.contype when 'p' then 0 when 'u' then 1 when 'f' then 2 \
           when 'c' then 3 else 4 end, con.conname",
        key_columns("conkey", "conrelid"),
        key_columns("confkey", "confrelid"),
    );
    read_rows(session, &sql)
        .await?
        .into_iter()
        .map(|row| {
            let mut cells = Cells::new(row);
            let name = cells.text()?;
            let contype = cells.text()?;
            let columns = cells.texts()?;
            let target_namespace = cells.optional_text()?;
            let target_relation = cells.optional_text()?;
            let target_columns = cells.texts()?;
            let expression = cells.optional_text()?;
            let definition = cells.text()?;
            let on_delete = cells.text()?;
            let on_update = cells.text()?;
            let deferrable = cells.bool()?;
            let deferred = cells.bool()?;
            let enforced = cells.bool()?;
            let validated = cells.bool()?;
            let kind = match contype.as_str() {
                "p" => Some(KeyKind::Primary),
                "u" => Some(KeyKind::Unique),
                "f" => Some(KeyKind::Foreign {
                    namespace: target_namespace.ok_or_else(|| unexpected("confrelid"))?,
                    relation: target_relation.ok_or_else(|| unexpected("confrelid"))?,
                    columns: target_columns,
                    on_delete: Some(action(&on_delete)?),
                    on_update: Some(action(&on_update)?),
                    deferrable: deferrable.then_some(if deferred {
                        Deferrable::InitiallyDeferred
                    } else {
                        Deferrable::InitiallyImmediate
                    }),
                    enforced: Some(enforced),
                    validated: Some(validated),
                }),
                "c" => Some(KeyKind::Check {
                    expression: expression.ok_or_else(|| unexpected("conbin"))?,
                    enforced: Some(enforced),
                    validated: Some(validated),
                }),
                _ => None,
            };
            Ok(ConstraintRow {
                key: kind.map(|kind| KeyInfo {
                    name: Some(name.clone()),
                    kind,
                    columns,
                }),
                name,
                contype,
                definition,
                validated,
            })
        })
        .collect()
}

pub(crate) struct Head {
    pub(crate) oid: i64,
    pub(crate) kind: RelationKind,
    pub(crate) unlogged: bool,
    /// `schema.name`, quoted where needed.
    name: String,
    pub(crate) comment: Option<String>,
    partition_key: Option<String>,
    view_definition: Option<String>,
    foreign_server: Option<String>,
    foreign_options: Option<String>,
}

pub(crate) async fn read_head(
    session: &mut dyn Session,
    namespace: &str,
    relation: &str,
) -> Result<Option<Head>> {
    let sql = format!(
        "select c.oid, c.relkind::text, c.relpersistence::text, \
           pg_catalog.quote_ident(n.nspname) || '.' || pg_catalog.quote_ident(c.relname), \
           d.description, \
           case when c.relkind = 'p' then pg_catalog.pg_get_partkeydef(c.oid) end, \
           case when c.relkind in ('v', 'm') then pg_catalog.pg_get_viewdef(c.oid, true) end, \
           (select pg_catalog.quote_ident(s.srvname) from pg_catalog.pg_foreign_table ft \
            join pg_catalog.pg_foreign_server s on s.oid = ft.ftserver \
            where ft.ftrelid = c.oid), \
           (select pg_catalog.string_agg( \
              pg_catalog.quote_ident(pg_catalog.split_part(o.opt, '=', 1)) || ' ' \
                || pg_catalog.quote_literal( \
                     pg_catalog.substr(o.opt, pg_catalog.strpos(o.opt, '=') + 1)), \
              ', ' order by o.ord) \
            from pg_catalog.pg_foreign_table ft, \
              pg_catalog.unnest(ft.ftoptions) with ordinality o(opt, ord) \
            where ft.ftrelid = c.oid) \
         from pg_catalog.pg_class c \
         join pg_catalog.pg_namespace n on n.oid = c.relnamespace \
         left join pg_catalog.pg_description d on d.objoid = c.oid \
           and d.classoid = 'pg_catalog.pg_class'::pg_catalog.regclass and d.objsubid = 0 \
         where c.relnamespace = {} and c.relname = {} and c.relkind in {KINDS}",
        namespace_oid(namespace),
        literal(relation)
    );
    let Some(row) = read_rows(session, &sql).await?.pop() else {
        return Ok(None);
    };
    let mut cells = Cells::new(row);
    Ok(Some(Head {
        oid: cells.int()?,
        kind: relation_kind(&cells.text()?)?,
        unlogged: cells.text()? == "u",
        name: cells.text()?,
        comment: cells.optional_text()?,
        partition_key: cells.optional_text()?,
        view_definition: cells.optional_text()?,
        foreign_server: cells.optional_text()?,
        foreign_options: cells.optional_text()?,
    }))
}

fn ddl(
    head: &Head,
    columns: &[ColumnRow],
    indexes: &[IndexRow],
    constraints: &[ConstraintRow],
) -> String {
    let mut out = String::from(DDL_HEADER);
    out.push('\n');
    let object = match head.kind {
        RelationKind::Table => "TABLE",
        RelationKind::View => "VIEW",
        RelationKind::MaterializedView => "MATERIALIZED VIEW",
        RelationKind::ForeignTable => "FOREIGN TABLE",
    };
    match head.kind {
        RelationKind::View | RelationKind::MaterializedView => {
            let definition = head.view_definition.as_deref().unwrap_or_default();
            let _ = write!(out, "CREATE {object} {} AS\n{definition}", head.name);
            if !definition.trim_end().ends_with(';') {
                out.push(';');
            }
            out.push('\n');
        }
        RelationKind::Table | RelationKind::ForeignTable => {
            let unlogged = if head.unlogged { "UNLOGGED " } else { "" };
            let _ = writeln!(out, "CREATE {unlogged}{object} {} (", head.name);
            let lines: Vec<String> = columns
                .iter()
                .map(|column| column_line(column, None))
                .chain(constraints.iter().map(|c| c.definition.clone()))
                .map(|line| format!("    {line}"))
                .collect();
            out.push_str(&lines.join(",\n"));
            out.push_str("\n)");
            if let Some(key) = &head.partition_key {
                let _ = write!(out, " PARTITION BY {key}");
            }
            if let Some(server) = &head.foreign_server {
                let _ = write!(out, "\nSERVER {server}");
                if let Some(options) = &head.foreign_options {
                    let _ = write!(out, "\nOPTIONS ({options})");
                }
            }
            out.push_str(";\n");
        }
    }

    let separate: Vec<&IndexRow> = indexes.iter().filter(|i| !i.from_constraint).collect();
    if !separate.is_empty() {
        out.push('\n');
        for index in separate {
            let _ = writeln!(out, "{};", index.definition);
        }
    }

    let comments = comments(object, &head.name, head.comment.as_deref(), columns);
    if !comments.is_empty() {
        out.push('\n');
        for comment in comments {
            let _ = writeln!(out, "{comment};");
        }
    }
    out
}

/// `COMMENT ON …` for the relation and its columns, without the `;`.
pub(crate) fn comments(
    object: &str,
    name: &str,
    comment: Option<&str>,
    columns: &[ColumnRow],
) -> Vec<String> {
    comment
        .map(|comment| format!("COMMENT ON {object} {name} IS {}", literal(comment)))
        .into_iter()
        .chain(columns.iter().filter_map(|column| {
            let comment = column.comment.as_deref()?;
            Some(format!(
                "COMMENT ON COLUMN {name}.{} IS {}",
                column.quoted,
                literal(comment)
            ))
        }))
        .collect()
}

/// `identity` holds the options of the sequence behind an identity column.
pub(crate) fn column_line(column: &ColumnRow, identity: Option<&str>) -> String {
    let mut line = format!("{} {}", column.quoted, column.type_name);
    if let Some(collation) = &column.collation {
        let _ = write!(line, " COLLATE {collation}");
    }
    let expression = column.expression.as_deref().unwrap_or_default();
    match (column.identity.as_str(), column.generated.as_str()) {
        ("a", _) => line.push_str(" GENERATED ALWAYS AS IDENTITY"),
        ("d", _) => line.push_str(" GENERATED BY DEFAULT AS IDENTITY"),
        (_, "s") => {
            let _ = write!(line, " GENERATED ALWAYS AS ({expression}) STORED");
        }
        (_, "v") => {
            let _ = write!(line, " GENERATED ALWAYS AS ({expression}) VIRTUAL");
        }
        _ => {
            if let Some(default) = &column.expression {
                let _ = write!(line, " DEFAULT {default}");
            }
        }
    }
    if let (Some(options), false) = (identity, column.identity.is_empty()) {
        let _ = write!(line, " ({options})");
    }
    if column.not_null {
        line.push_str(" NOT NULL");
    }
    line
}
