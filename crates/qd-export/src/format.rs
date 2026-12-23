use std::io::{self, Write};

use qd_engine::RowSink;

use crate::{
    CsvOptions, CsvSink, InsertOptions, InsertSink, JsonLayout, JsonSink, TsvOptions, TsvSink,
};

/// One of the five formats with its options, for a shell that makes the sink of each file from
/// one choice of the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowFormat {
    Csv(CsvOptions),
    Tsv(TsvOptions),
    Json(JsonLayout),
    Insert(Box<InsertOptions>),
}

impl RowFormat {
    pub fn extension(&self) -> &'static str {
        match self {
            Self::Csv(_) => "csv",
            Self::Tsv(_) => "tsv",
            Self::Json(JsonLayout::Array) => "json",
            Self::Json(JsonLayout::Lines) => "jsonl",
            Self::Insert(_) => "sql",
        }
    }

    /// Fails with `InvalidInput` when the options cannot be read back, as [`CsvSink::new`] says.
    pub fn sink<W: Write + Send + 'static>(&self, writer: W) -> io::Result<Box<dyn RowSink>> {
        Ok(match self {
            Self::Csv(options) => Box::new(CsvSink::new(writer, options.clone())?),
            Self::Tsv(options) => Box::new(TsvSink::new(writer, options.clone())?),
            Self::Json(layout) => Box::new(JsonSink::new(writer, *layout)),
            Self::Insert(options) => Box::new(InsertSink::new(writer, (**options).clone())),
        })
    }
}
