use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use qd_engine::{RowSink, TableOutput, TableOutputs, Written};

use crate::{FileOptions, FileOutput, RowFormat, TempFiles};

/// The files of [`Engine::export_tables`](qd_engine::Engine::export_tables): one for each table,
/// or numbered ones.
pub struct TableFiles {
    tables: Vec<TableFile>,
    options: FileOptions,
    temp: TempFiles,
    kept: Arc<Mutex<Vec<Vec<PathBuf>>>>,
}

pub struct TableFile {
    /// Without the `.gz` [`FileOptions::gzip`] adds.
    pub path: PathBuf,
    pub format: RowFormat,
}

impl TableFiles {
    /// `tables` are those of the [`TablesExport`](qd_engine::TablesExport), in its order.
    pub fn new(tables: Vec<TableFile>, options: FileOptions) -> Self {
        Self {
            kept: Arc::new(Mutex::new(vec![Vec::new(); tables.len()])),
            tables,
            options,
            temp: TempFiles::default(),
        }
    }

    pub fn temp_files(&self) -> TempFiles {
        self.temp.clone()
    }

    /// The files of the table at `index`; none until it is done.
    pub fn kept(&self, index: usize) -> Vec<PathBuf> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)[index].clone()
    }
}

impl TableOutputs for TableFiles {
    fn open(&self, index: usize, written: Arc<Written>) -> io::Result<Box<dyn TableOutput>> {
        let table = &self.tables[index];
        Ok(Box::new(TableFileOutput {
            output: FileOutput::open(&table.path, self.options, self.temp.clone(), written)?,
            format: table.format.clone(),
            index,
            kept: Arc::clone(&self.kept),
        }))
    }
}

struct TableFileOutput {
    output: FileOutput,
    format: RowFormat,
    index: usize,
    kept: Arc<Mutex<Vec<Vec<PathBuf>>>>,
}

impl TableOutput for TableFileOutput {
    fn sink(&mut self) -> io::Result<Box<dyn RowSink>> {
        let format = self.format.clone();
        self.output
            .sink(Box::new(move |writer| format.sink(writer)))
    }

    fn finish(self: Box<Self>) -> io::Result<()> {
        let paths = self.output.finish(true)?;
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)[self.index] = paths;
        Ok(())
    }
}
