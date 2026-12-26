use std::io::{self, Write};

use qd_core::{DocumentColumn, Value};
use qd_engine::{DocumentShape, RowSink};

use crate::{
    CsvOptions, CsvSink, InsertOptions, InsertSink, JsonLayout, JsonSink, TsvOptions, TsvSink,
};

/// One of the formats with its options, for a shell that makes the sink of each file from
/// one choice of the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowFormat {
    Csv(CsvOptions),
    Tsv(TsvOptions),
    Json(JsonLayout),
    /// The whole documents of a document database, as its own tools write them.
    Documents(JsonLayout),
    Insert(Box<InsertOptions>),
}

impl RowFormat {
    /// This format for a document database, where JSON holds the documents themselves.
    pub fn for_documents(self) -> Self {
        match self {
            Self::Json(layout) => Self::Documents(layout),
            other => other,
        }
    }

    /// What the engine gives [`sink`](Self::sink) of each document: the whole of it, or a cell for
    /// each of `columns`, where a missing key is an empty field whatever `NULL` is written as.
    pub fn document_shape(&self, columns: Option<Vec<DocumentColumn>>) -> DocumentShape {
        let null = match self {
            Self::Documents(_) => return DocumentShape::Whole,
            Self::Csv(options) => options.null.as_str(),
            Self::Tsv(options) => options.null.as_str(),
            Self::Json(_) | Self::Insert(_) => "",
        };
        DocumentShape::Columns {
            columns,
            missing: match null {
                "" => Value::Null,
                _ => Value::Text(String::new()),
            },
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            Self::Csv(_) => "csv",
            Self::Tsv(_) => "tsv",
            Self::Json(JsonLayout::Array) | Self::Documents(JsonLayout::Array) => "json",
            Self::Json(JsonLayout::Lines) | Self::Documents(JsonLayout::Lines) => "jsonl",
            Self::Insert(_) => "sql",
        }
    }

    /// Fails with `InvalidInput` when the options cannot be read back, as [`CsvSink::new`] says.
    pub fn sink<W: Write + Send + 'static>(&self, writer: W) -> io::Result<Box<dyn RowSink>> {
        Ok(match self {
            Self::Csv(options) => Box::new(CsvSink::new(writer, options.clone())?),
            Self::Tsv(options) => Box::new(TsvSink::new(writer, options.clone())?),
            Self::Json(layout) => Box::new(JsonSink::new(writer, *layout)),
            Self::Documents(layout) => Box::new(JsonSink::documents(writer, *layout)),
            Self::Insert(options) => Box::new(InsertSink::new(writer, (**options).clone())),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use qd_core::Column;

    use super::*;

    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The line of a document whose first key is there, whose second holds `null`, and that has no
    /// third.
    fn line(format: &RowFormat) -> String {
        let DocumentShape::Columns { missing, .. } = format.document_shape(None) else {
            panic!("whole documents");
        };
        let columns = ["a", "b", "c", "d"].map(|name| Column {
            name: name.into(),
            type_name: "int".into(),
            nullable: None,
            origin: None,
        });
        let out = Shared::default();
        let mut sink = format.sink(out.clone()).unwrap();
        sink.begin(&columns).unwrap();
        let row = vec![Value::Int(1), Value::Null, missing, Value::Int(4)];
        sink.rows(&[row]).unwrap();
        sink.finish().unwrap();
        let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        text.lines().last().unwrap().to_owned()
    }

    #[test]
    fn a_missing_key_is_an_empty_field_whatever_null_is() {
        assert_eq!(line(&RowFormat::Csv(CsvOptions::default())), "1,,,4");
        let null = CsvOptions {
            null: "NULL".into(),
            ..CsvOptions::default()
        };
        assert_eq!(line(&RowFormat::Csv(null)), "1,NULL,,4");
        let tsv = RowFormat::Tsv(TsvOptions::default());
        assert_eq!(line(&tsv), "1\t\\N\t\t4");
    }

    #[test]
    fn json_of_documents_holds_them_whole() {
        for layout in [JsonLayout::Array, JsonLayout::Lines] {
            let plain = RowFormat::Json(layout);
            let format = plain.clone().for_documents();
            assert_eq!(format, RowFormat::Documents(layout));
            assert_eq!(format.extension(), plain.extension());
            assert_eq!(format.document_shape(None), DocumentShape::Whole);
        }
        let csv = RowFormat::Csv(CsvOptions::default());
        assert_eq!(csv.clone().for_documents(), csv);
    }
}
