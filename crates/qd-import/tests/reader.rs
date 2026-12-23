//! The CSV reader: quotes, line breaks in a cell, BOM, CRLF, empty and NULL cells, line numbers,
//! text that is not UTF-8.

use std::io::{BufRead, BufReader, Read};

use qd_engine::SourceError;
use qd_import::{CsvReader, Record};

fn read_all(bytes: &[u8], delimiter: u8, null: Option<&str>) -> Result<Vec<Record>, SourceError> {
    let mut reader = CsvReader::new(bytes, delimiter, null.map(str::to_owned));
    let mut records = Vec::new();
    while let Some(record) = reader.next_record()? {
        records.push(record);
    }
    Ok(records)
}

fn cells(bytes: &[u8]) -> Vec<Vec<Option<String>>> {
    read_all(bytes, b',', None)
        .unwrap()
        .into_iter()
        .map(|record| record.cells)
        .collect()
}

fn lines(bytes: &[u8]) -> Vec<u64> {
    read_all(bytes, b',', None)
        .unwrap()
        .into_iter()
        .map(|record| record.line)
        .collect()
}

fn row(cells: &[Option<&str>]) -> Vec<Option<String>> {
    cells.iter().map(|cell| cell.map(str::to_owned)).collect()
}

#[test]
fn plain_cells() {
    assert_eq!(
        cells(b"id,name\n1,paid\n2,pending\n"),
        [
            row(&[Some("id"), Some("name")]),
            row(&[Some("1"), Some("paid")]),
            row(&[Some("2"), Some("pending")]),
        ]
    );
}

#[test]
fn the_last_line_needs_no_line_break() {
    assert_eq!(
        cells(b"a,b\n1,2"),
        [row(&[Some("a"), Some("b")]), row(&[Some("1"), Some("2")])]
    );
}

#[test]
fn empty_file_and_blank_lines() {
    assert!(cells(b"").is_empty());
    assert!(cells(b"\n\n\r\n").is_empty());
    assert_eq!(
        cells(b"\n\na\n\n\nb\n\n"),
        [row(&[Some("a")]), row(&[Some("b")])]
    );
    assert_eq!(lines(b"\n\na\n\n\nb\n\n"), [3, 6]);
}

#[test]
fn quotes_hold_delimiters_quotes_and_line_breaks() {
    assert_eq!(
        cells(b"\"a,b\",\"say \"\"hi\"\"\",\"line\nnext\",\"cr\r\nlf\"\n"),
        [row(&[
            Some("a,b"),
            Some("say \"hi\""),
            Some("line\nnext"),
            Some("cr\r\nlf")
        ])]
    );
    assert_eq!(cells(b"\"\"\"\"\n"), [row(&[Some("\"")])]);
}

#[test]
fn a_quote_inside_an_unquoted_cell_is_text() {
    assert_eq!(
        cells(b"5\" pipe,a\"b\"\n"),
        [row(&[Some("5\" pipe"), Some("a\"b\"")])]
    );
}

#[test]
fn text_after_a_closing_quote_joins_the_cell() {
    assert_eq!(
        cells(b"\"a\"b,\"x\" \"y\"\n"),
        [row(&[Some("ab"), Some("x \"y\"")])]
    );
}

#[test]
fn empty_is_null_and_quoted_empty_is_text() {
    assert_eq!(
        cells(b",\"\",x,\n"),
        [row(&[None, Some(""), Some("x"), None])]
    );
    assert_eq!(cells(b"\"\"\n"), [row(&[Some("")])]);
    assert_eq!(cells(b",\n"), [row(&[None, None])]);
}

#[test]
fn null_text_without_quotes_is_null() {
    let records = read_all(b"NULL,\"NULL\",null,\\N,NULLx\n", b',', Some("NULL")).unwrap();
    assert_eq!(
        records[0].cells,
        row(&[None, Some("NULL"), Some("null"), Some("\\N"), Some("NULLx")])
    );
    let records = read_all(b"\\N,,\"\\N\"\n", b',', Some("\\N")).unwrap();
    assert_eq!(records[0].cells, row(&[None, None, Some("\\N")]));
    let records = read_all(b"NULL\n", b',', None).unwrap();
    assert_eq!(records[0].cells, row(&[Some("NULL")]));
}

#[test]
fn spaces_are_kept() {
    assert_eq!(cells(b" a , b \n"), [row(&[Some(" a "), Some(" b ")])]);
    assert_eq!(cells(b" ,\" \"\n"), [row(&[Some(" "), Some(" ")])]);
}

#[test]
fn crlf_lf_and_lone_cr_end_records() {
    let expected = [row(&[Some("a"), Some("b")]), row(&[Some("1"), Some("2")])];
    assert_eq!(cells(b"a,b\r\n1,2\r\n"), expected);
    assert_eq!(cells(b"a,b\n1,2\n"), expected);
    assert_eq!(cells(b"a,b\r1,2\r"), expected);
    assert_eq!(lines(b"a\r\nb\r\nc"), [1, 2, 3]);
    assert_eq!(lines(b"a\rb\rc"), [1, 2, 3]);
    assert_eq!(lines(b"a\n\rb"), [1, 3]);
}

#[test]
fn a_record_starts_on_its_line_after_line_breaks_in_cells() {
    let file = b"id,note\n1,\"two\nlines\"\n2,\"three\r\nlines\r\nhere\"\n3,x\n4,\"\"\n";
    assert_eq!(lines(file), [1, 2, 4, 7, 8]);
}

#[test]
fn bom_is_skipped() {
    let records = read_all(b"\xEF\xBB\xBFid,name\n1,a\n", b',', None).unwrap();
    assert_eq!(records[0].cells, row(&[Some("id"), Some("name")]));
    assert_eq!(records[0].line, 1);
    assert_eq!(cells(b"\xEF\xBB\xBF"), Vec::<Vec<Option<String>>>::new());
    assert_eq!(cells(b"\xEF\xBB\xBF\"q\"\n"), [row(&[Some("q")])]);
}

#[test]
fn a_bom_after_the_start_is_text() {
    assert_eq!(cells(b"a\n\xEF\xBB\xBFb\n")[1], row(&[Some("\u{feff}b")]));
}

#[test]
fn text_beyond_ascii() {
    assert_eq!(
        cells("jméno,poznámka\nDvořák Jan A,\"😀, ẁ\"\n日本,한국\n".as_bytes()),
        [
            row(&[Some("jméno"), Some("poznámka")]),
            row(&[Some("Dvořák Jan A"), Some("😀, ẁ")]),
            row(&[Some("日本"), Some("한국")]),
        ]
    );
}

#[test]
fn text_that_is_not_utf8_names_its_line() {
    let file = b"id,name\n1,ok\n2,caf\xE9\n";
    let error = read_all(file, b',', None).unwrap_err();
    assert!(
        matches!(error, SourceError::NotUtf8 { line: 3 }),
        "{error:?}"
    );
    let file = b"id,name\n1,\"multi\nline \x81\"\n";
    let error = read_all(file, b',', None).unwrap_err();
    assert!(
        matches!(error, SourceError::NotUtf8 { line: 2 }),
        "{error:?}"
    );
    let utf16 = b"\xFF\xFEi\0d\0\n\0";
    assert!(matches!(
        read_all(utf16, b',', None),
        Err(SourceError::NotUtf8 { line: 1 })
    ));
}

#[test]
fn an_unclosed_quote_names_the_line_it_opened_on() {
    let error = read_all(b"a,b\n1,2\n3,\"open\nstill\n", b',', None).unwrap_err();
    assert!(
        matches!(error, SourceError::Unclosed { line: 3 }),
        "{error:?}"
    );
    let error = read_all(b"\"", b',', None).unwrap_err();
    assert!(
        matches!(error, SourceError::Unclosed { line: 1 }),
        "{error:?}"
    );
}

#[test]
fn a_closing_quote_at_the_end_of_the_file_closes() {
    assert_eq!(cells(b"\"a\""), [row(&[Some("a")])]);
    assert_eq!(cells(b"a,\"\""), [row(&[Some("a"), Some("")])]);
}

#[test]
fn rows_may_differ_in_cells() {
    assert_eq!(
        cells(b"a,b,c\n1\n1,2,3,4\n"),
        [
            row(&[Some("a"), Some("b"), Some("c")]),
            row(&[Some("1")]),
            row(&[Some("1"), Some("2"), Some("3"), Some("4")]),
        ]
    );
}

#[test]
fn other_delimiters() {
    for delimiter in *b";\t|" {
        let d = delimiter as char;
        let file = format!("a{d}b\n\"x{d}y\"{d}2,5\n");
        let records = read_all(file.as_bytes(), delimiter, None).unwrap();
        assert_eq!(
            records[1].cells,
            row(&[Some(&format!("x{d}y")), Some("2,5")])
        );
    }
}

/// One byte per read, so every state crosses a buffer boundary.
struct Trickle<'a>(&'a [u8]);

impl Read for Trickle<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        match self.0.split_first() {
            Some((&byte, rest)) if !out.is_empty() => {
                out[0] = byte;
                self.0 = rest;
                Ok(1)
            }
            _ => Ok(0),
        }
    }
}

#[test]
fn records_read_the_same_one_byte_at_a_time() {
    let file =
        "\u{feff}id,\"note\"\r\n1,\"a \"\"b\"\"\r\nc\"\r\n2,,\"\"\r\n\r\n3,😀 ẁ,\"x\"y\r4,NULL,end"
            .as_bytes();
    let whole = read_all(file, b',', Some("NULL")).unwrap();
    let mut reader = CsvReader::new(
        BufReader::with_capacity(1, Trickle(file)),
        b',',
        Some("NULL".to_owned()),
    );
    let mut trickled = Vec::new();
    while let Some(record) = reader.next_record().unwrap() {
        trickled.push(record);
    }
    assert_eq!(trickled, whole);
    assert_eq!(reader.position(), file.len() as u64);
    assert_eq!(
        whole.iter().map(|record| record.line).collect::<Vec<_>>(),
        [1, 2, 4, 6, 7]
    );
    assert_eq!(whole[1].cells, row(&[Some("1"), Some("a \"b\"\r\nc")]));
    assert_eq!(whole[2].cells, row(&[Some("2"), None, Some("")]));
    assert_eq!(whole[3].cells, row(&[Some("3"), Some("😀 ẁ"), Some("xy")]));
    assert_eq!(whole[4].cells, row(&[Some("4"), None, Some("end")]));
}

#[test]
fn position_counts_bytes_read() {
    let file = b"\xEF\xBB\xBFa,b\n1,2\n";
    let mut reader = CsvReader::new(&file[..], b',', None);
    assert_eq!(reader.position(), 0);
    reader.next_record().unwrap();
    assert_eq!(reader.position(), 7);
    reader.next_record().unwrap();
    assert_eq!(reader.position(), file.len() as u64);
    assert!(reader.next_record().unwrap().is_none());
    let mut buffered = BufReader::new(&file[..]);
    assert!(buffered.fill_buf().unwrap().starts_with(b"\xEF"));
}
