use qd_core::{DbKind, ServerInfo};

use crate::Dialect;

/// Where the statement will run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub dialect: Dialect,
    /// The first two numbers of the server's version; `None` when unknown, and the statement then
    /// uses forms every version runs.
    pub version: Option<(u32, u32)>,
    /// A table here is written without its namespace.
    pub default_namespace: String,
}

impl Target {
    /// `None` for MySQL or MariaDB while the server is not known.
    pub fn of(
        kind: DbKind,
        server: Option<&ServerInfo>,
        default_namespace: impl Into<String>,
    ) -> Option<Self> {
        let dialect = Dialect::of(kind, server.map(|server| server.product.as_str()))?;
        Some(Self {
            dialect,
            version: server.and_then(|server| version(&server.version)),
            default_namespace: default_namespace.into(),
        })
    }

    pub fn kind(&self) -> DbKind {
        self.dialect.kind()
    }

    pub(crate) fn at_least(&self, major: u32) -> bool {
        self.version.is_some_and(|(found, _)| found >= major)
    }
}

/// `16.0.4315.2` → (16, 0); `11.8.3-MariaDB-ubu2404` → (11, 8).
fn version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor: String = parts
        .next()
        .unwrap_or("0")
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    Some((major, minor.parse().unwrap_or(0)))
}

/// What sort of value a column holds, for how a typed value is written and which totals fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    Number,
    Text,
    Date,
    /// A date and time without a time zone.
    DateTime,
    /// A point in time: `timestamptz`, `datetimeoffset`, MySQL's `TIMESTAMP`.
    Instant,
    Bool,
    /// A column of another type (`time`, `json`, `interval`…): values are written as text.
    Other,
    /// A computed column: only the server knows.
    Unknown,
}

impl ValueKind {
    pub fn is_date(self) -> bool {
        matches!(self, Self::Date | Self::DateTime | Self::Instant)
    }
}

/// The kind of a column whose type the server names `type_name`.
pub fn value_kind(type_name: &str, dialect: Dialect) -> ValueKind {
    let lower = type_name.trim().to_ascii_lowercase();
    let base = lower.split('(').next().unwrap_or("").trim();
    match dialect {
        Dialect::Postgres => postgres_kind(&without_modifiers(&lower)),
        Dialect::MySql | Dialect::MariaDb => mysql_kind(base, &lower),
        Dialect::SqlServer => sqlserver_kind(base),
        Dialect::Sqlite => sqlite_kind(&lower),
    }
}

/// `timestamp(3) with time zone` → `timestamp with time zone`.
fn without_modifiers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            c if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn postgres_kind(base: &str) -> ValueKind {
    match base {
        "smallint" | "integer" | "bigint" | "int2" | "int4" | "int8" | "int" | "numeric"
        | "decimal" | "real" | "double precision" | "float4" | "float8" | "smallserial"
        | "serial" | "bigserial" => ValueKind::Number,
        "text" | "character varying" | "varchar" | "character" | "char" | "bpchar" | "name"
        | "citext" | "uuid" => ValueKind::Text,
        "date" => ValueKind::Date,
        "timestamp" | "timestamp without time zone" => ValueKind::DateTime,
        "timestamptz" | "timestamp with time zone" => ValueKind::Instant,
        "boolean" | "bool" => ValueKind::Bool,
        _ => ValueKind::Other,
    }
}

fn mysql_kind(base: &str, whole: &str) -> ValueKind {
    let first = base.split_whitespace().next().unwrap_or("");
    if first == "tinyint" && whole.starts_with("tinyint(1)") {
        return ValueKind::Bool;
    }
    match first {
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "decimal"
        | "numeric" | "dec" | "fixed" | "float" | "double" | "real" | "year" => ValueKind::Number,
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set"
        | "uuid" | "inet4" | "inet6" => ValueKind::Text,
        "date" => ValueKind::Date,
        "datetime" => ValueKind::DateTime,
        "timestamp" => ValueKind::Instant,
        "bool" | "boolean" => ValueKind::Bool,
        _ => ValueKind::Other,
    }
}

fn sqlserver_kind(base: &str) -> ValueKind {
    match base {
        "tinyint" | "smallint" | "int" | "bigint" | "decimal" | "numeric" | "money"
        | "smallmoney" | "float" | "real" => ValueKind::Number,
        "char" | "varchar" | "nchar" | "nvarchar" | "text" | "ntext" | "uniqueidentifier"
        | "sysname" => ValueKind::Text,
        "date" => ValueKind::Date,
        "datetime" | "datetime2" | "smalldatetime" => ValueKind::DateTime,
        "datetimeoffset" => ValueKind::Instant,
        "bit" => ValueKind::Bool,
        _ => ValueKind::Other,
    }
}

/// By the declared type's text, as SQLite gives a column its affinity, with dates and booleans
/// read from the words a table usually declares them with.
fn sqlite_kind(declared: &str) -> ValueKind {
    if declared.contains("time") {
        ValueKind::DateTime
    } else if declared.contains("date") {
        ValueKind::Date
    } else if declared.contains("bool") {
        ValueKind::Bool
    } else if declared.contains("int")
        || declared.contains("real")
        || declared.contains("floa")
        || declared.contains("doub")
        || declared.contains("num")
        || declared.contains("dec")
    {
        ValueKind::Number
    } else if declared.contains("char") || declared.contains("clob") || declared.contains("text") {
        ValueKind::Text
    } else {
        ValueKind::Other
    }
}

/// SQL Server reads a `datetime` or `smalldatetime` written `'2026-01-02'` by the session's
/// language: under British it is 1 February.
pub(crate) fn is_old_sqlserver_datetime(type_name: &str) -> bool {
    let lower = type_name.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "datetime" | "smalldatetime")
}

/// SQL Server types whose Sum overflows at `int` and whose Avg drops the fraction.
pub(crate) fn sqlserver_integer(type_name: &str) -> Option<IntegerWidth> {
    let lower = type_name.trim().to_ascii_lowercase();
    match lower.split('(').next().unwrap_or("").trim() {
        "tinyint" | "smallint" | "int" => Some(IntegerWidth::Narrow),
        "bigint" => Some(IntegerWidth::Wide),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IntegerWidth {
    Narrow,
    Wide,
}
