#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    /// The server's own type name, e.g. `int4`, `public.qd_mood`, `bigint unsigned`.
    pub type_name: String,
    /// `None` when the database does not say.
    pub nullable: Option<bool>,
    /// The table column the values come from, as the server reports it. `None` for expressions and
    /// when the server does not say.
    pub origin: Option<ColumnOrigin>,
}

/// Where a result column's values come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnOrigin {
    /// PostgreSQL: the table's OID and the column's attribute number, named by
    /// `Introspector::origins`.
    Oid { table: u32, column: i16 },
    /// MySQL, MariaDB, SQLite: the names the server reports.
    Named {
        namespace: String,
        relation: String,
        column: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    /// Kept as `f32` so `0.1` prints as the server prints it, not as `0.10000000149`.
    Float32(f32),
    Float64(f64),
    /// The server's text, never routed through `f64`.
    Decimal(String),
    /// Also carries enum and set labels.
    Text(String),
    Bytes(Vec<u8>),
    /// ISO 8601 text at the server's full precision.
    Date(String),
    Time(String),
    Timestamp(String),
    TimestampTz(String),
    Uuid(String),
    Json(String),
    Array(Vec<Value>),
    /// A type with no decoder yet. Boxed so every `Value` stays 32 bytes instead of 48:
    /// about 96 MB less for one million rows of six columns.
    Other(Box<OtherValue>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherValue {
    pub type_name: String,
    /// The server's text form, or hex for binary data.
    pub text: String,
}

pub type Row = Vec<Value>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn value_is_32_bytes() {
        assert_eq!(size_of::<Value>(), 32);
    }
}
