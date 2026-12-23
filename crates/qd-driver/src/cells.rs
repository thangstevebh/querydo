use qd_core::{Error, Result, Row, Value};

/// Reads one catalog row cell by cell, in order, for an [`Introspector`](crate::Introspector).
pub struct Cells(std::vec::IntoIter<Value>);

impl Cells {
    pub fn new(row: Row) -> Self {
        Self(row.into_iter())
    }

    fn next(&mut self) -> Result<Value> {
        self.0.next().ok_or_else(|| unexpected("row width"))
    }

    pub fn text(&mut self) -> Result<String> {
        self.optional_text()?
            .ok_or_else(|| unexpected("a null value"))
    }

    pub fn optional_text(&mut self) -> Result<Option<String>> {
        match self.next()? {
            Value::Null => Ok(None),
            Value::Text(text) => Ok(Some(text)),
            _ => Err(unexpected("a text value")),
        }
    }

    /// A boolean, or 0 and 1 from a database without one (MySQL, SQLite).
    pub fn bool(&mut self) -> Result<bool> {
        self.optional_bool()?
            .ok_or_else(|| unexpected("a null value"))
    }

    pub fn optional_bool(&mut self) -> Result<Option<bool>> {
        boolean(self.next()?)
    }

    /// An array of booleans; null reads as empty.
    pub fn bools(&mut self) -> Result<Vec<bool>> {
        match self.next()? {
            Value::Null => Ok(Vec::new()),
            Value::Array(values) => values
                .into_iter()
                .map(|value| boolean(value)?.ok_or_else(|| unexpected("a boolean array")))
                .collect(),
            _ => Err(unexpected("a boolean array")),
        }
    }

    pub fn int(&mut self) -> Result<i64> {
        self.optional_int()?
            .ok_or_else(|| unexpected("a null value"))
    }

    pub fn optional_int(&mut self) -> Result<Option<i64>> {
        match self.next()? {
            Value::Null => Ok(None),
            Value::Int(value) => Ok(Some(value)),
            Value::UInt(value) => i64::try_from(value)
                .map(Some)
                .map_err(|_| unexpected("a smaller integer")),
            _ => Err(unexpected("an integer value")),
        }
    }

    pub fn texts(&mut self) -> Result<Vec<String>> {
        match self.next()? {
            Value::Null => Ok(Vec::new()),
            Value::Array(values) => values
                .into_iter()
                .map(|value| match value {
                    Value::Text(text) => Ok(text),
                    _ => Err(unexpected("a text array")),
                })
                .collect(),
            _ => Err(unexpected("a text array")),
        }
    }
}

fn boolean(value: Value) -> Result<Option<bool>> {
    match value {
        Value::Null => Ok(None),
        Value::Bool(value) => Ok(Some(value)),
        Value::Int(0) | Value::UInt(0) => Ok(Some(false)),
        Value::Int(1) | Value::UInt(1) => Ok(Some(true)),
        _ => Err(unexpected("a boolean value")),
    }
}

/// The catalog answered in a shape the introspector does not expect: a bug, or a server it was
/// never run against. The message says what was expected, never the value.
pub fn unexpected(what: &str) -> Error {
    Error::Unsupported(format!("this catalog answer (unexpected {what})"))
}
