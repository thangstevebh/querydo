//! Reads CSV for the engine's import path: [`sniff`] guesses the delimiter and the header,
//! [`ColumnMap`] matches the file's columns to the table's, and [`CsvSource`] is a
//! [`RowSource`](qd_engine::RowSource) that reads the file in batches, so memory does not grow with
//! the number of rows. UTF-8 only.

mod map;
mod reader;
mod sniff;
mod source;

pub use map::{ColumnMap, MapError, is_binary, labels, name_choices, position_choices};
pub use reader::{CsvReader, Record};
pub use sniff::{DELIMITERS, SNIFF_BYTES, Sniffed, sniff, sniff_as, sniff_bytes};
pub use source::{CsvOptions, CsvSource};
