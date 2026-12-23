use qd_core::{DbKind, Value};
use qd_sql::KeyValue;

/// One column of a foreign key, as [`match_filter`] compares it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyMatch<'a> {
    /// In the relation searched.
    pub column: &'a str,
    /// The type of the column `value` was read from.
    pub type_name: &'a str,
    pub value: &'a Value,
}

/// The WHERE text of table data that follows a foreign key: from a row to the one it points at, or
/// to the rows that point at it. `None` when a value is `NULL`, which matches no row.
pub fn match_filter(key: &[KeyMatch<'_>], kind: DbKind) -> Option<String> {
    let key: Vec<KeyValue> = key
        .iter()
        .map(|key| KeyValue {
            column: key.column.to_owned(),
            type_name: key.type_name.to_owned(),
            // As the server writes it, which a `FLOAT` read in full also matches.
            value: qd_sql::cell_value(Some(key.value), key.type_name, false, kind),
        })
        .collect();
    qd_sql::match_filter(&key, kind)
}
