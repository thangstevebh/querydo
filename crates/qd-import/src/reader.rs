use std::io::BufRead;

use qd_engine::SourceError;

const BOM: &[u8] = b"\xEF\xBB\xBF";

/// One record of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Where it starts, from 1, as an editor counts: `\n`, `\r\n` and a lone `\r` each end a
    /// line, inside quotes too.
    pub line: u64,
    /// `None` for `NULL`: an empty cell without quotes, or one that is the NULL text without
    /// quotes. A quoted cell is always text, so `""` is an empty string.
    pub cells: Vec<Option<String>>,
}

/// Reads CSV record by record (RFC 4180): cells between `delimiter`s; a cell in double quotes
/// may hold the delimiter, line breaks and `""` for a quote. A UTF-8 byte order mark at the
/// start is skipped; blank lines are skipped. Text after a closing quote joins the cell, as
/// most readers do. A quote left open at the end of the file is an error.
pub struct CsvReader<R> {
    input: R,
    delimiter: u8,
    null_text: Option<String>,
    line: u64,
    position: u64,
    /// The last byte was a `\r`, so a `\n` now ends no new line.
    after_cr: bool,
    /// Bytes of a byte order mark matched at the start of the file; `None` once past it.
    bom: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// Before the first byte of a cell.
    Start,
    Unquoted,
    Quoted,
    /// A quote inside a quoted cell: the cell ends, or a second quote stands for one.
    QuoteInQuoted,
    /// Text after the closing quote.
    AfterQuote,
}

impl<R: BufRead> CsvReader<R> {
    pub fn new(input: R, delimiter: u8, null_text: Option<String>) -> Self {
        Self {
            input,
            delimiter,
            null_text,
            line: 1,
            position: 0,
            after_cr: false,
            bom: Some(0),
        }
    }

    /// Bytes read so far.
    pub fn position(&self) -> u64 {
        self.position
    }

    /// `None` at the end of the file.
    pub fn next_record(&mut self) -> Result<Option<Record>, SourceError> {
        let mut cells: Vec<Option<String>> = Vec::new();
        let mut cell: Vec<u8> = Vec::new();
        let mut quoted = false;
        let mut state = State::Start;
        let mut line = self.line;
        loop {
            let buffer = self.input.fill_buf()?;
            if buffer.is_empty() {
                if let Some(matched) = self.bom.take().filter(|&matched| matched > 0) {
                    cell.extend_from_slice(&BOM[..matched]);
                    state = State::Unquoted;
                }
                if state == State::Quoted {
                    return Err(SourceError::Unclosed { line });
                }
                if cells.is_empty() && state == State::Start {
                    return Ok(None);
                }
                cells.push(cell_value(self.null_text.as_deref(), cell, quoted, line)?);
                return Ok(Some(Record { line, cells }));
            }
            let mut used = 0;
            let mut ended = false;
            for &byte in buffer {
                used += 1;
                if let Some(matched) = self.bom {
                    if byte == BOM[matched] {
                        self.bom = (matched + 1 < BOM.len()).then_some(matched + 1);
                        continue;
                    }
                    // Bytes that only began like a byte order mark are text.
                    self.bom = None;
                    if matched > 0 {
                        cell.extend_from_slice(&BOM[..matched]);
                        state = State::Unquoted;
                    }
                }
                let newline = byte == b'\n' || byte == b'\r';
                let crlf = byte == b'\n' && self.after_cr;
                if newline && !crlf {
                    self.line += 1;
                }
                self.after_cr = byte == b'\r';
                match state {
                    State::Quoted => {
                        if byte == b'"' {
                            state = State::QuoteInQuoted;
                        } else {
                            cell.push(byte);
                        }
                    }
                    State::QuoteInQuoted if byte == b'"' => {
                        cell.push(b'"');
                        state = State::Quoted;
                    }
                    State::Start if byte == b'"' => {
                        quoted = true;
                        state = State::Quoted;
                    }
                    // A blank line, or the `\n` of a `\r\n` that ended the last record.
                    State::Start if newline && cells.is_empty() => {
                        line = self.line;
                    }
                    _ if byte == self.delimiter => {
                        let done = std::mem::take(&mut cell);
                        cells.push(cell_value(self.null_text.as_deref(), done, quoted, line)?);
                        quoted = false;
                        state = State::Start;
                    }
                    _ if newline => {
                        ended = true;
                        break;
                    }
                    _ => {
                        cell.push(byte);
                        state = match state {
                            State::QuoteInQuoted | State::AfterQuote => State::AfterQuote,
                            _ => State::Unquoted,
                        };
                    }
                }
            }
            self.input.consume(used);
            self.position += used as u64;
            if ended {
                cells.push(cell_value(self.null_text.as_deref(), cell, quoted, line)?);
                return Ok(Some(Record { line, cells }));
            }
        }
    }
}

fn cell_value(
    null_text: Option<&str>,
    bytes: Vec<u8>,
    quoted: bool,
    line: u64,
) -> Result<Option<String>, SourceError> {
    let text = String::from_utf8(bytes).map_err(|_| SourceError::NotUtf8 { line })?;
    let null = !quoted && (text.is_empty() || null_text == Some(&*text));
    Ok((!null).then_some(text))
}
