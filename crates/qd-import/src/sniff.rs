use std::fs::File;
use std::io::Read;
use std::path::Path;

use qd_engine::SourceError;

use crate::reader::CsvReader;

/// Bytes [`sniff`] reads from the start of the file.
pub const SNIFF_BYTES: usize = 64 << 10;

/// The delimiters [`sniff`] tries, in the order it prefers them on a tie.
pub const DELIMITERS: [u8; 4] = *b",;\t|";

/// What [`sniff`] guessed; the user can change both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sniffed {
    pub delimiter: u8,
    /// The first record names the columns.
    pub header: bool,
    /// The cells of the first record by that delimiter, `NULL` as empty text: the names when
    /// it is a header. Empty for a file without records.
    pub first: Vec<String>,
}

/// Guesses from the first [`SNIFF_BYTES`] of the file:
/// - the delimiter: of [`DELIMITERS`], the one that splits every record read into the same
///   number of cells, more than one; the most cells when several do, `,` when none does;
/// - the header: the first record names the columns when each of its cells is a column of the
///   table, without regard to case, or when none of them reads as a number.
pub fn sniff(path: &Path, table_columns: &[String]) -> Result<Sniffed, SourceError> {
    let (sample, whole) = read_sample(path)?;
    sniff_bytes(&sample, whole, table_columns)
}

/// [`sniff`] with the delimiter the user chose: only the header is guessed.
pub fn sniff_as(
    path: &Path,
    delimiter: u8,
    table_columns: &[String],
) -> Result<Sniffed, SourceError> {
    let (sample, whole) = read_sample(path)?;
    first_record(cut(&sample, whole), delimiter, table_columns)
}

fn read_sample(path: &Path) -> Result<(Vec<u8>, bool), SourceError> {
    let mut sample = Vec::with_capacity(SNIFF_BYTES);
    File::open(path)?
        .take(SNIFF_BYTES as u64 + 1)
        .read_to_end(&mut sample)?;
    let whole = sample.len() <= SNIFF_BYTES;
    sample.truncate(SNIFF_BYTES);
    Ok((sample, whole))
}

/// A sample that is not the whole file ends at its last line break.
fn cut(sample: &[u8], whole: bool) -> &[u8] {
    match whole {
        true => sample,
        false => match sample.iter().rposition(|&byte| byte == b'\n') {
            Some(end) => &sample[..=end],
            None => &[],
        },
    }
}

/// [`sniff`] on the start of a file; `whole` when it is all of it. Else the sample ends at its
/// last line break, so no character or line is cut, and a quoted cell still open there is left
/// out.
pub fn sniff_bytes(
    sample: &[u8],
    whole: bool,
    table_columns: &[String],
) -> Result<Sniffed, SourceError> {
    let sample = cut(sample, whole);
    let mut best: Option<(u8, usize)> = None;
    for delimiter in DELIMITERS {
        let Some(width) = width(sample, whole, delimiter)? else {
            continue;
        };
        if width > 1 && best.is_none_or(|(_, most)| width > most) {
            best = Some((delimiter, width));
        }
    }
    let delimiter = best.map_or(DELIMITERS[0], |(delimiter, _)| delimiter);
    first_record(sample, delimiter, table_columns)
}

fn first_record(
    sample: &[u8],
    delimiter: u8,
    table_columns: &[String],
) -> Result<Sniffed, SourceError> {
    let mut reader = CsvReader::new(sample, delimiter, None);
    let first: Vec<String> = match reader.next_record() {
        Ok(Some(record)) => record
            .cells
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect(),
        Ok(None) | Err(SourceError::Unclosed { .. }) => Vec::new(),
        Err(error) => return Err(error),
    };
    let header = !first.is_empty() && is_header(&first, table_columns);
    Ok(Sniffed {
        delimiter,
        header,
        first,
    })
}

/// The cells every record has by `delimiter`; `None` when records differ or there is none.
fn width(sample: &[u8], whole: bool, delimiter: u8) -> Result<Option<usize>, SourceError> {
    let mut reader = CsvReader::new(sample, delimiter, None);
    let mut widths = Vec::new();
    loop {
        match reader.next_record() {
            Ok(Some(record)) => widths.push(record.cells.len()),
            Ok(None) => break,
            Err(SourceError::Unclosed { .. }) if !whole => break,
            Err(SourceError::Unclosed { .. }) => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    let Some(&first) = widths.first() else {
        return Ok(None);
    };
    Ok(widths.iter().all(|&width| width == first).then_some(first))
}

fn is_header(first: &[String], table_columns: &[String]) -> bool {
    let named = first.iter().all(|cell| {
        table_columns
            .iter()
            .any(|column| column.eq_ignore_ascii_case(cell))
    });
    named || !first.iter().any(|cell| is_number(cell))
}

fn is_number(text: &str) -> bool {
    let text = text.trim();
    text.bytes().any(|byte| byte.is_ascii_digit()) && text.parse::<f64>().is_ok()
}
