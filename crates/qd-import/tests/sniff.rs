//! Guessing the delimiter and the header.

use std::io::Write;

use qd_engine::SourceError;
use qd_import::{SNIFF_BYTES, Sniffed, sniff, sniff_as, sniff_bytes};

fn columns(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn guess(text: &str, table: &[&str]) -> Sniffed {
    sniff_bytes(text.as_bytes(), true, &columns(table)).unwrap()
}

#[test]
fn each_delimiter_is_found() {
    for (text, delimiter) in [
        ("id,name,amount\n1,a,2.5\n2,b,3\n", b','),
        ("id;name;amount\n1;a;2,5\n2;b;3,0\n", b';'),
        ("id\tname\tamount\n1\ta\t2.5\n", b'\t'),
        ("id|name|amount\n1|a|2.5\n", b'|'),
    ] {
        assert_eq!(guess(text, &[]).delimiter, delimiter, "{text:?}");
    }
}

#[test]
fn the_delimiter_that_splits_every_line_alike_wins() {
    // Commas as decimal marks split rows unevenly; semicolons split each into three.
    let text = "id;name;amount\n1;a;2,5\n2;b,c;3\n3;d;4,75\n";
    assert_eq!(guess(text, &[]).delimiter, b';');
}

#[test]
fn a_delimiter_inside_quotes_does_not_count() {
    let text = "id;note\n1;\"a,b,c\"\n2;\"x,y\"\n";
    assert_eq!(guess(text, &[]).delimiter, b';');
    let text = "id,note\n1,\"a;b\"\n2,\"c;d;e\"\n";
    assert_eq!(guess(text, &[]).delimiter, b',');
}

#[test]
fn more_cells_win_a_tie() {
    let text = "a,b;c,d\n1,2;3,4\n";
    let sniffed = guess(text, &[]);
    assert_eq!(sniffed.delimiter, b',');
    assert_eq!(sniffed.first, ["a", "b;c", "d"]);
    let text = "a;b;c,d\n1;2;3,4\n";
    assert_eq!(guess(text, &[]).delimiter, b';');
}

#[test]
fn equal_cells_go_by_order() {
    let text = "a,b|c\n1,2|3\n";
    assert_eq!(guess(text, &[]).delimiter, b',');
    let text = "a|b;c\n1|2;3\n";
    assert_eq!(guess(text, &[]).delimiter, b';');
}

#[test]
fn one_column_or_uneven_rows_fall_back_to_comma() {
    assert_eq!(guess("name\nalice\nbob\n", &[]).delimiter, b',');
    assert_eq!(guess("a,b\n1\n1,2,3\n", &[]).delimiter, b',');
    assert_eq!(guess("a;b\n1\n1;2;3\n", &[]).delimiter, b',');
}

#[test]
fn header_when_names_match_the_table() {
    let sniffed = guess("ID,Name,2024\n1,a,5\n", &["id", "name", "2024"]);
    assert!(sniffed.header);
    assert_eq!(sniffed.first, ["ID", "Name", "2024"]);
}

#[test]
fn header_when_no_cell_is_a_number() {
    assert!(guess("order id,customer\n1,a\n", &["id"]).header);
    assert!(guess("x,y\n", &[]).header);
}

#[test]
fn no_header_when_a_cell_is_a_number() {
    for text in [
        "1,alice\n2,bob\n",
        "alice,2.5\nbob,3\n",
        "alice,-7\n",
        "alice,1e3\n",
        "alice, 42 \n",
    ] {
        assert!(!guess(text, &["id", "name"]).header, "{text:?}");
    }
}

#[test]
fn words_that_parse_as_floats_are_not_numbers() {
    assert!(guess("inf,nan,infinity\n1,2,3\n", &[]).header);
    assert!(guess("NaN,x\n", &[]).header);
}

#[test]
fn empty_file_and_header_only() {
    let sniffed = guess("", &["id"]);
    assert_eq!(sniffed.delimiter, b',');
    assert!(!sniffed.header);
    assert!(sniffed.first.is_empty());
    let sniffed = guess("id;name\n", &["id", "name"]);
    assert_eq!(sniffed.delimiter, b';');
    assert!(sniffed.header);
    assert_eq!(sniffed.first, ["id", "name"]);
}

#[test]
fn bom_and_crlf() {
    let sniffed = guess("\u{feff}id;name\r\n1;a\r\n", &["id", "name"]);
    assert_eq!(sniffed.delimiter, b';');
    assert!(sniffed.header);
    assert_eq!(sniffed.first, ["id", "name"]);
}

#[test]
fn empty_header_cells_read_as_empty_names() {
    let sniffed = guess("id,,name\n1,2,3\n", &[]);
    assert_eq!(sniffed.first, ["id", "", "name"]);
}

#[test]
fn not_utf8_is_an_error() {
    let error = sniff_bytes(b"id,name\n1,caf\xE9\n", true, &[]).unwrap_err();
    assert!(
        matches!(error, SourceError::NotUtf8 { line: 2 }),
        "{error:?}"
    );
}

#[test]
fn a_sample_cut_in_a_character_or_a_line_is_not_an_error() {
    let mut text = String::from("id;note\n");
    while text.len() < SNIFF_BYTES {
        text.push_str("1;ẁ😀 ẁ😀 ẁ😀\n");
    }
    for cut in [SNIFF_BYTES - 1, SNIFF_BYTES - 2, SNIFF_BYTES - 3] {
        let sniffed = sniff_bytes(&text.as_bytes()[..cut], false, &[]).unwrap();
        assert_eq!(sniffed.delimiter, b';', "cut at {cut}");
        assert!(sniffed.header);
    }
}

#[test]
fn a_quoted_cell_open_at_the_cut_is_left_out() {
    let mut text = String::from("id|note\n");
    while text.len() < SNIFF_BYTES - 100 {
        text.push_str("1|x\n");
    }
    text.push_str("2|\"many\nlines\nof\nnote");
    let sniffed = sniff_bytes(text.as_bytes(), false, &[]).unwrap();
    assert_eq!(sniffed.delimiter, b'|');
}

#[test]
fn the_file_reads_only_its_start() {
    let dir = std::env::temp_dir().join(format!("qd-import-sniff-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("big.csv");
    let mut file = std::fs::File::create(&path).unwrap();
    writeln!(file, "id;name").unwrap();
    for n in 0..20_000 {
        writeln!(file, "{n};name {n}").unwrap();
    }
    // Past the sample: a line that would break the guess.
    writeln!(file, "x,y,z,w").unwrap();
    drop(file);
    assert!(std::fs::metadata(&path).unwrap().len() > SNIFF_BYTES as u64);
    let sniffed = sniff(&path, &columns(&["id", "name"])).unwrap();
    assert_eq!(sniffed.delimiter, b';');
    assert!(sniffed.header);
    let small = dir.join("small.csv");
    std::fs::write(&small, "a,b\n1,2").unwrap();
    assert_eq!(sniff(&small, &[]).unwrap().delimiter, b',');
    assert!(matches!(
        sniff(&dir.join("missing.csv"), &[]),
        Err(SourceError::Io(_))
    ));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_chosen_delimiter_only_guesses_the_header() {
    let dir = std::env::temp_dir().join(format!("qd-import-sniff-as-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("orders.csv");
    std::fs::write(&path, "id;note\n1;\"a,b\"\n2;c\n").unwrap();
    let table = columns(&["id", "note"]);
    assert_eq!(sniff(&path, &table).unwrap().delimiter, b';');

    let by_comma = sniff_as(&path, b',', &table).unwrap();
    assert_eq!(by_comma.delimiter, b',');
    assert_eq!(by_comma.first, ["id;note"]);
    // `id;note` is no column of the table, but no cell is a number either.
    assert!(by_comma.header);

    let by_semicolon = sniff_as(&path, b';', &table).unwrap();
    assert_eq!(
        by_semicolon,
        Sniffed {
            delimiter: b';',
            header: true,
            first: vec!["id".into(), "note".into()],
        }
    );

    let numbers = dir.join("numbers.csv");
    std::fs::write(&numbers, "\u{feff}1|2,5\n3|4\n").unwrap();
    let sniffed = sniff_as(&numbers, b'|', &table).unwrap();
    assert_eq!(
        (sniffed.first.as_slice(), sniffed.header),
        (&["1".to_owned(), "2,5".to_owned()][..], false)
    );

    let empty = dir.join("empty.csv");
    std::fs::write(&empty, "").unwrap();
    let sniffed = sniff_as(&empty, b'\t', &table).unwrap();
    assert_eq!(
        (sniffed.delimiter, sniffed.header, sniffed.first.len()),
        (b'\t', false, 0)
    );

    let latin1 = dir.join("latin1.csv");
    std::fs::write(&latin1, b"id;caf\xe9\n").unwrap();
    assert!(matches!(
        sniff_as(&latin1, b';', &table),
        Err(SourceError::NotUtf8 { line: 1 })
    ));
    assert!(matches!(
        sniff_as(&dir.join("missing.csv"), b',', &table),
        Err(SourceError::Io(_))
    ));
    std::fs::remove_dir_all(&dir).unwrap();
}
