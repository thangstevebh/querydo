use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use qd_engine::{RowSource, SourceBatch, SourceError};

use crate::map::ColumnMap;
use crate::reader::CsvReader;

/// How [`CsvSource`] reads the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvOptions {
    pub delimiter: u8,
    /// The first record names the columns and is not imported.
    pub header: bool,
    /// Cells that are this text without quotes are `NULL`, as empty cells always are.
    pub null_text: Option<String>,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            delimiter: b',',
            header: true,
            null_text: None,
        }
    }
}

/// The rows of a CSV file for [`SessionHandle::import`](qd_engine::SessionHandle::import), in
/// the columns of [`ColumnMap::target`]. A record with more or fewer cells than the map's file
/// columns stops it with [`SourceError::Cells`].
pub struct CsvSource {
    reader: CsvReader<BufReader<File>>,
    header: bool,
    file_columns: usize,
    sources: Vec<usize>,
    floats: Vec<bool>,
}

impl CsvSource {
    pub fn open(path: &Path, options: &CsvOptions, map: &ColumnMap) -> Result<Self, SourceError> {
        let file = File::open(path)?;
        Ok(Self {
            reader: CsvReader::new(
                BufReader::with_capacity(64 << 10, file),
                options.delimiter,
                options.null_text.clone(),
            ),
            header: options.header,
            file_columns: map.file_columns(),
            sources: map.sources(),
            floats: map.floats(),
        })
    }
}

impl RowSource for CsvSource {
    fn read(&mut self, max: usize) -> Result<SourceBatch, SourceError> {
        if std::mem::take(&mut self.header) {
            self.reader.next_record()?;
        }
        let mut batch = SourceBatch {
            rows: Vec::with_capacity(max.min(10_000)),
            lines: Vec::with_capacity(max.min(10_000)),
            position: 0,
        };
        while batch.rows.len() < max {
            let Some(record) = self.reader.next_record()? else {
                break;
            };
            if record.cells.len() != self.file_columns {
                return Err(SourceError::Cells {
                    line: record.line,
                    cells: record.cells.len(),
                    expected: self.file_columns,
                });
            }
            let mut cells = record.cells;
            let row = self
                .sources
                .iter()
                .zip(&self.floats)
                .map(|(&index, &float)| match cells[index].take() {
                    Some(text) if float => match qd_sql::mysql_float_text(&text) {
                        Some(sent) => Some(sent.to_owned()),
                        None => Some(text),
                    },
                    cell => cell,
                })
                .collect();
            batch.rows.push(row);
            batch.lines.push(record.line);
        }
        batch.position = self.reader.position();
        Ok(batch)
    }
}
