//! CSV, TSV, JSON and SQL `INSERT` writers for the engine's export path. Each one is a
//! [`RowSink`](qd_engine::RowSink) that writes batch by batch through a fixed buffer, so memory
//! does not grow with the number of rows. [`FileOutput`] puts what they write in a file, compressed
//! or split when asked.

mod csv;
mod file;
mod format;
mod gzip;
mod insert;
mod json;
mod names;
mod size;
mod tables;
mod tsv;

pub use csv::{CsvOptions, CsvSink};
pub use file::{
    FileOptions, FileOutput, FileWriter, OpenSink, TempFiles, existing_files, is_gzip_name,
};
pub use format::RowFormat;
pub use insert::{InsertColumn, InsertOptions, InsertPlan, InsertSink, KeepsNumbers};
pub use json::{JsonLayout, JsonSink};
pub use names::table_file_names;
pub use qd_core::value_text;
pub use size::file_size;
pub use tables::{TableFile, TableFiles};
pub use tsv::{TsvOptions, TsvSink};
