//! Every cell of the type tables saved back as the text it was read: the `UPDATE` must match its
//! row by the old value, and the value read back must be the one read before. Then each cell as the
//! row's key: its `WHERE` must find the row. Then each row typed into a new row, read back as it
//! was. The table is a real one, which the metadata connection sees.

use std::collections::HashMap;

use qd_core::{ConnectionConfig, Value, value_text};
use qd_driver::Outcome;
use qd_engine::{
    ColumnEdit, EditTarget, Editable, EditedRow, Edits, Engine, KeyColumn, Metadata, NewRow,
    RunState, SaveError, Secrets, SessionHandle, Settings,
};

use super::Suite;

const TABLE: &str = "qd_literals";
const FLOATS: &str = "qd_random_floats";

/// A cell that did not save back as it was, or as the key did not find its row: its column, the
/// row's `id`, what happened.
#[derive(Debug, Clone, PartialEq)]
pub struct Miss {
    pub as_key: bool,
    /// Typed into a new row.
    pub new_row: bool,
    pub column: String,
    pub id: String,
    pub what: String,
}

pub async fn open(url: &str) -> (SessionHandle, Metadata) {
    let (config, secret) = ConnectionConfig::from_url(url).expect("not a valid test URL");
    let engine = Engine::with_default_drivers(Settings::default());
    let session = engine
        .open(
            &config,
            &Secrets::database(secret.clone()),
            engine.session_options(),
        )
        .await
        .unwrap_or_else(|error| panic!("cannot reach {url} ({error})"));
    let metadata = engine.metadata(&config);
    metadata.connect(&Secrets::database(secret)).await.unwrap();
    (session, metadata)
}

pub async fn exec(session: &SessionHandle, sql: &str) {
    let mut run = session.run(sql).await.unwrap();
    assert_eq!(run.finished().await.state, RunState::Done, "{sql}");
}

async fn table(session: &SessionHandle) -> (Vec<qd_core::Column>, Vec<qd_core::Row>) {
    read(session, TABLE).await
}

pub(super) async fn read(
    session: &SessionHandle,
    table: &str,
) -> (Vec<qd_core::Column>, Vec<qd_core::Row>) {
    let sql = format!("select * from {table} order by id");
    let mut run = session.run(&sql).await.unwrap();
    run.load_all();
    let status = run.finished().await;
    assert_eq!(status.state, RunState::Done, "{sql}");
    let Some(Outcome::Rows { columns }) = status.outcome else {
        panic!("{sql}: no rows");
    };
    let rows = run.buffer().rows(0..run.buffer().len());
    (columns, rows.iter().cloned().collect())
}

/// The same kind of value with the same text: `NaN` is `NaN` here.
pub(super) fn same(a: &Value, b: &Value) -> bool {
    let (mut x, mut y) = (String::new(), String::new());
    std::mem::discriminant(a) == std::mem::discriminant(b)
        && value_text(a, &mut x) == value_text(b, &mut y)
}

/// A statement of a suite's setup, for a real table `name`.
pub(super) fn real_table(sql: &str, name: &str) -> String {
    sql.replace(
        "create temporary table qd_types",
        &format!("create table {name}"),
    )
    .replace("create table #qd_types", &format!("create table {name}"))
    .replace("insert into qd_types", &format!("insert into {name}"))
    .replace("insert into #qd_types", &format!("insert into {name}"))
}

/// Saves each editable cell of the suite's table back, one save per cell. A cell that misses
/// leaves the table as the save left it, so the table is read again after one.
pub async fn misses(url: &str, suite: &Suite) -> Vec<Miss> {
    let (session, metadata) = open(url).await;
    exec(&session, &format!("drop table if exists {TABLE}")).await;
    for sql in suite.setup {
        exec(&session, &real_table(sql, TABLE)).await;
    }
    let select = format!("select * from {TABLE} order by id");
    let (mut columns, mut rows) = table(&session).await;
    let found = metadata.editable(&columns, &select).await.unwrap();
    let Editable::Yes(target) = found else {
        panic!("{url}: {TABLE} is not editable: {found:?}");
    };
    let mut misses = Vec::new();
    for column in 0..columns.len() {
        let ColumnEdit::Editable { .. } = &target.columns[column] else {
            continue;
        };
        for row in 0..rows.len() {
            let old = rows[row][column].clone();
            let new = match &old {
                Value::Null => None,
                value => Some(value_text(value, &mut String::new()).to_owned()),
            };
            let edits = Edits {
                target: target.clone(),
                columns: columns.clone(),
                rows: vec![EditedRow {
                    row,
                    values: rows[row].clone(),
                    cells: vec![(column, new)],
                }],
                inserted: Vec::new(),
                deleted: Vec::new(),
                filter: None,
            };
            let plan = session.prepare_save(&edits).unwrap();
            let what = match session.save(plan).await {
                Ok(saved) => match saved.rows[0].values.as_slice() {
                    [(_, back)] if same(back, &old) => None,
                    back => Some(format!("read back {back:?}, was {old:?}")),
                },
                Err(error) => Some(error.to_string()),
            };
            if let Some(what) = what {
                let id = value_text(&rows[row][0], &mut String::new()).to_owned();
                misses.push(Miss {
                    as_key: false,
                    new_row: false,
                    column: columns[column].name.clone(),
                    id,
                    what,
                });
                (columns, rows) = table(&session).await;
            }
        }
    }
    for column in 1..columns.len() {
        for (row, values) in rows.iter().enumerate() {
            if let Some(what) = key_miss(&session, &target, &columns, values, row, column).await {
                misses.push(Miss {
                    as_key: true,
                    new_row: false,
                    column: columns[column].name.clone(),
                    id: value_text(&values[0], &mut String::new()).to_owned(),
                    what,
                });
            }
        }
    }
    misses.extend(new_row_misses(&session, &target, &columns, &rows).await);
    exec(&session, &format!("drop table {TABLE}")).await;
    session.close().await.unwrap();
    metadata.close().await.unwrap();
    misses
}

/// Each row typed again into a new row, every cell that takes a value as it was read: the row
/// read back must hold what was read. A row that does not saves each cell alone, to name the
/// cells that miss.
async fn new_row_misses(
    session: &SessionHandle,
    target: &EditTarget,
    columns: &[qd_core::Column],
    rows: &[qd_core::Row],
) -> Vec<Miss> {
    let typed: Vec<usize> = (1..columns.len())
        .filter(|&column| target.insert[column].takes_value())
        .collect();
    let mut misses = Vec::new();
    for (row, values) in rows.iter().enumerate() {
        let id = value_text(&values[0], &mut String::new()).to_owned();
        let whole = 100_000 + row * 100;
        if new_row(session, target, columns, values, whole, &typed)
            .await
            .is_none()
        {
            continue;
        }
        let mut named = false;
        for &column in &typed {
            let alone = whole + column;
            if let Some(what) = new_row(session, target, columns, values, alone, &[column]).await {
                named = true;
                misses.push(Miss {
                    as_key: false,
                    new_row: true,
                    column: columns[column].name.clone(),
                    id: id.clone(),
                    what,
                });
            }
        }
        if !named {
            misses.push(Miss {
                as_key: false,
                new_row: true,
                column: "*".to_owned(),
                id,
                what: "the whole row misses, no cell alone".to_owned(),
            });
        }
    }
    misses
}

/// Saves a new row with `id` and the cells of `values` in `typed`; what went wrong, if anything.
async fn new_row(
    session: &SessionHandle,
    target: &EditTarget,
    columns: &[qd_core::Column],
    values: &qd_core::Row,
    id: usize,
    typed: &[usize],
) -> Option<String> {
    let text = |value: &Value| match value {
        Value::Null => None,
        value => Some(value_text(value, &mut String::new()).to_owned()),
    };
    let mut cells = vec![(0, Some(id.to_string()))];
    cells.extend(typed.iter().map(|&column| (column, text(&values[column]))));
    let edits = Edits {
        target: target.clone(),
        columns: columns.to_vec(),
        rows: Vec::new(),
        inserted: vec![NewRow { cells }],
        deleted: Vec::new(),
        filter: None,
    };
    let plan = match session.prepare_save(&edits) {
        Ok(plan) => plan,
        Err(error) => return Some(error.to_string()),
    };
    let saved = match session.save(plan).await {
        Ok(saved) => saved,
        Err(error) => return Some(error.to_string()),
    };
    let Some(back) = &saved.inserted[0].values else {
        return Some("not read back".to_owned());
    };
    let wrong: Vec<String> = typed
        .iter()
        .filter_map(|&column| {
            let read = back
                .iter()
                .find(|(index, _)| *index == column)
                .map(|(_, v)| v);
            match read {
                Some(read) if same(read, &values[column]) => None,
                read => Some(format!(
                    "{}: read back {read:?}, was {:?}",
                    columns[column].name, values[column]
                )),
            }
        })
        .collect();
    (!wrong.is_empty()).then(|| wrong.join("; "))
}

/// The cell of `column` used as the row's key, as a table keyed on that column would be: the save
/// sets `id` to itself, so it matches the row only when the key's `WHERE` finds it.
async fn key_miss(
    session: &SessionHandle,
    target: &EditTarget,
    columns: &[qd_core::Column],
    values: &qd_core::Row,
    row: usize,
    column: usize,
) -> Option<String> {
    let id = value_text(&values[0], &mut String::new()).to_owned();
    let edits = Edits {
        target: EditTarget {
            key: vec![KeyColumn {
                index: column,
                column: columns[column].name.clone(),
            }],
            ..target.clone()
        },
        columns: columns.to_vec(),
        rows: vec![EditedRow {
            row,
            values: values.clone(),
            cells: vec![(0, Some(id))],
        }],
        inserted: Vec::new(),
        deleted: Vec::new(),
        filter: None,
    };
    let plan = session.prepare_save(&edits).unwrap();
    session
        .save(plan)
        .await
        .err()
        .map(|error| error.to_string())
}

/// A cell known not to save back as it was read (`as_key` false), not to find its row when it
/// is the key (true), or not to read back as it was typed into a new row (`new_row`): column,
/// the rows' `id`, why. A cell that saves no longer fails `check`, and any cell not listed fails
/// it.
pub struct Known {
    pub as_key: bool,
    pub new_row: bool,
    pub column: &'static str,
    pub ids: &'static [&'static str],
    pub why: &'static str,
}

pub const POSTGRES: &[Known] = &[Known {
    as_key: true,
    new_row: false,
    column: "js",
    ids: &["1", "2", "3", "4"],
    why: "json has no btree operator class, so it is never a primary key; nor has it `=`",
}];

pub const MYSQL: &[Known] = &[Known {
    as_key: true,
    new_row: false,
    column: "js",
    ids: &["1", "2", "3"],
    why: "a JSON column is never a key (ERROR 3152), and JSON = '…' compares JSON with a string",
}];

/// MariaDB's JSON is text, so it compares as text does.
pub const MARIADB: &[Known] = &[];

pub const SQLITE: &[Known] = &[];

pub const SQLSERVER: &[Known] = &[];

/// The suite's misses are the cells of `expected`, no more, no fewer.
pub async fn check(url: &str, suite: &Suite, expected: &[Known]) {
    let misses = misses(url, suite).await;
    let mut found: Vec<(bool, bool, &str, &str)> = misses
        .iter()
        .map(|miss| {
            let column = miss.column.as_str();
            (miss.as_key, miss.new_row, column, miss.id.as_str())
        })
        .collect();
    let mut wanted: Vec<(bool, bool, &str, &str)> = expected
        .iter()
        .flat_map(|known| {
            let key = (known.as_key, known.new_row, known.column);
            known.ids.iter().map(move |id| (key.0, key.1, key.2, *id))
        })
        .collect();
    found.sort_unstable();
    wanted.sort_unstable();
    assert_eq!(
        found, wanted,
        "{url}: cells that did not save back or find their row: {misses:#?}"
    );
}

/// SplitMix64: the same numbers from the same seed on every machine.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// Half from random bits, half short decimals such as `1234567e-7`. The exponents keep clear
    /// of the ends of the range, where the server's rounding of the literal would overflow.
    fn float(&mut self) -> String {
        if self.next() & 1 == 0 {
            let bits = (self.below(2) << 31) | ((2 + self.below(252)) << 23) | self.below(1 << 23);
            format!("{:e}", f32::from_bits(bits as u32))
        } else {
            self.decimal(9, 12)
        }
    }

    fn double(&mut self) -> String {
        if self.next() & 1 == 0 {
            let bits = (self.below(2) << 63) | ((2 + self.below(2044)) << 52) | self.below(1 << 52);
            format!("{:e}", f64::from_bits(bits))
        } else {
            self.decimal(17, 30)
        }
    }

    fn decimal(&mut self, digits: u32, exponent: i64) -> String {
        let digits = 1 + self.below(u64::from(digits)) as u32;
        // Never 0: `-0` and `0` are one number with two texts.
        let mantissa = 1 + self.below(10u64.pow(digits) - 1);
        let sign = if self.next() & 1 == 0 { "" } else { "-" };
        let exponent = self.below(2 * exponent as u64 + 1) as i64 - exponent;
        format!("{sign}{mantissa}e{exponent}")
    }
}

/// `count` random `FLOAT` and `DOUBLE` numbers from `seed`. First each number as the row's key,
/// with `n`, the same in every row, as the edited cell: the key finds its row, and every row whose
/// number reads the same (a `FLOAT` the server writes in 6 digits, or a short decimal drawn twice),
/// so nothing is saved and the message says so. Then each cell saves back as it was read. Keys go
/// first: saving a `FLOAT` back stores the 6 digits the server wrote, no longer the random number.
///
/// With `exact_floats` on, a `FLOAT` reads as the number stored, so only a number drawn twice reads
/// like another, and the key's index finds the row.
pub async fn random_floats(url: &str, count: usize, seed: u64) {
    let (session, metadata) = open(url).await;
    let exact = session.exact_floats();
    exec(&session, &format!("drop table if exists {FLOATS}")).await;
    exec(
        &session,
        &format!(
            "create table {FLOATS} (id int primary key, f4 float, f8 double, n int, index (f4))"
        ),
    )
    .await;
    let mut random = Random(seed);
    let mut numbers: Vec<(String, String)> = (0..count)
        .map(|_| (random.float(), random.double()))
        .collect();
    // Two numbers the server writes the same, `3.40282e+38`, whatever the seed draws.
    for (f4, f8) in [("3.40282e38", "1.5"), ("3.4028234e38", "2.5")] {
        numbers.push((f4.to_owned(), f8.to_owned()));
    }
    for (chunk, rows) in numbers.chunks(100).enumerate() {
        let values: Vec<String> = rows
            .iter()
            .enumerate()
            .map(|(ix, (f4, f8))| format!("({}, {f4}, {f8}, 0)", chunk * 100 + ix + 1))
            .collect();
        exec(
            &session,
            &format!("insert into {FLOATS} values {}", values.join(", ")),
        )
        .await;
    }
    let select = format!("select * from {FLOATS} order by id");
    let (columns, rows) = read(&session, FLOATS).await;
    assert_eq!(rows.len(), numbers.len(), "{url}");
    let found = metadata.editable(&columns, &select).await.unwrap();
    let Editable::Yes(target) = found else {
        panic!("{url}: {FLOATS} is not editable: {found:?}");
    };
    let text = |value: &Value| value_text(value, &mut String::new()).to_owned();
    // The server reads the literal as a `DOUBLE`, then stores it in 4 bytes.
    let stored: Vec<f32> = numbers
        .iter()
        .map(|(f4, _)| f4.parse::<f64>().unwrap() as f32)
        .collect();
    for (row, number) in rows.iter().zip(&stored) {
        let read = match row[1] {
            Value::Float32(read) => read,
            ref other => panic!("{url}: {other:?}"),
        };
        let expected = if exact {
            *number
        } else {
            format!("{number:.5e}").parse().unwrap()
        };
        assert_eq!(read.to_bits(), expected.to_bits(), "{url}: id {:?}", row[0]);
    }
    let mut same_text: [HashMap<String, u64>; 2] = Default::default();
    for row in &rows {
        for (column, counts) in same_text.iter_mut().enumerate() {
            *counts.entry(text(&row[column + 1])).or_default() += 1;
        }
    }

    let by_key = |column: usize, row: usize| Edits {
        target: EditTarget {
            key: vec![KeyColumn {
                index: column,
                column: columns[column].name.clone(),
            }],
            ..target.clone()
        },
        columns: columns.clone(),
        rows: vec![EditedRow {
            row,
            values: rows[row].clone(),
            cells: vec![(3, Some("0".to_owned()))],
        }],
        inserted: Vec::new(),
        deleted: Vec::new(),
        filter: None,
    };
    if exact {
        let plan = session.prepare_save(&by_key(1, 0)).unwrap();
        let update = plan
            .statements()
            .into_iter()
            .find(|sql| sql.starts_with("update"))
            .unwrap();
        let explain = format!("explain {}", update.trim_end_matches(';'));
        let mut run = session.run(&explain).await.unwrap();
        run.load_all();
        let status = run.finished().await;
        let Some(Outcome::Rows { columns }) = status.outcome else {
            panic!("{url}: {explain}: no rows");
        };
        let key = columns.iter().position(|c| c.name == "key").unwrap();
        let plans: Vec<qd_core::Row> = run
            .buffer()
            .rows(0..run.buffer().len())
            .iter()
            .cloned()
            .collect();
        assert!(
            plans
                .iter()
                .any(|plan| plan[key] == Value::Text("f4".to_owned())),
            "{url}: {explain} does not use the index: {plans:?}"
        );
    }

    let mut misses = Vec::new();
    for column in [1, 2] {
        for (row, values) in rows.iter().enumerate() {
            let id = text(&values[0]);
            let plan = session.prepare_save(&by_key(column, row)).unwrap();
            let twins = same_text[column - 1][&text(&values[column])];
            let result = session.save(plan).await;
            let fine = match (&result, twins) {
                (Ok(_), 1) => true,
                (Err(SaveError::Changed { matched, .. }), twins) if twins > 1 => {
                    *matched == twins
                        && result.as_ref().unwrap_err().to_string().contains(&format!(
                            "matches {twins} rows of {FLOATS}, and querydo can't tell them apart"
                        ))
                }
                _ => false,
            };
            if !fine {
                misses.push(format!(
                    "key {} of id {id} ({} rows read the same): {:?}",
                    columns[column].name,
                    twins,
                    result.map(|_| "saved").map_err(|error| error.to_string())
                ));
            }
        }
    }
    for column in [1, 2] {
        for (row, values) in rows.iter().enumerate() {
            let old = values[column].clone();
            let edits = Edits {
                target: target.clone(),
                columns: columns.clone(),
                rows: vec![EditedRow {
                    row,
                    values: values.clone(),
                    cells: vec![(column, Some(text(&old)))],
                }],
                inserted: Vec::new(),
                deleted: Vec::new(),
                filter: None,
            };
            let plan = session.prepare_save(&edits).unwrap();
            let what = match session.save(plan).await {
                Ok(saved) => match saved.rows[0].values.as_slice() {
                    [(_, back)] if same(back, &old) => None,
                    back => Some(format!("read back {back:?}, was {old:?}")),
                },
                Err(error) => Some(error.to_string()),
            };
            if let Some(what) = what {
                misses.push(format!(
                    "cell {} of id {}: {what}",
                    columns[column].name,
                    text(&values[0])
                ));
            }
        }
    }
    exec(&session, &format!("drop table {FLOATS}")).await;
    session.close().await.unwrap();
    metadata.close().await.unwrap();
    let [f4, f8] = same_text.map(|counts| counts.values().filter(|n| **n > 1).sum::<u64>());
    if exact {
        let mut drawn: HashMap<u32, u64> = HashMap::new();
        for number in &stored {
            *drawn.entry(number.to_bits()).or_default() += 1;
        }
        let twice: u64 = drawn.values().filter(|n| **n > 1).sum();
        assert_eq!(f4, twice, "{url}: FLOAT keys that read like another");
    }
    assert!(
        misses.is_empty(),
        "{url}: {} misses on {} rows ({f4} FLOAT and {f8} DOUBLE keys read like another): \
         {misses:#?}",
        misses.len(),
        rows.len()
    );
    eprintln!(
        "{url}: {} rows, {f4} FLOAT and {f8} DOUBLE keys read like another",
        rows.len()
    );
}
