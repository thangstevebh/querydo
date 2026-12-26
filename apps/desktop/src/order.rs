//! Sorting the loaded rows of a result: what a value sorts by, and the order of rows by a list of
//! columns.
//!
//! Numbers go by value, a decimal compared exactly, never through `f64`; times by the instant,
//! a time with an offset taken to UTC first; `false` before `true`; text by Unicode with case
//! ignored, then by case. A value not readable as its type (`NaN`, a date the server writes
//! in a way this does not read) goes after the others, by its text; NULL goes last. Both stay
//! at the end, descending too. Rows that tie keep the order they were loaded in.
//!
//! The keys and the order are worked out on every core (`rayon`), so a sort stays under a second on
//! chips slower than the one it is measured on.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::Range;

use qd_core::Value;
use qd_engine::ResultBuffer;
use qd_export::value_text;
use rayon::prelude::*;

/// Rows read from the buffer in one go, by one thread.
const CHUNK: usize = 20_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    Ascending,
    Descending,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SortBy {
    /// Of the result's columns, from 0.
    pub col: usize,
    pub direction: Direction,
}

/// The order after a click on the head of `col`: alone, by that column ascending, descending, then
/// not at all; with Shift, the column joins the order, or turns in its place.
pub fn clicked(mut by: Vec<SortBy>, col: usize, shift: bool) -> Vec<SortBy> {
    let at = by.iter().position(|sort| sort.col == col);
    let next = match at.map(|at| by[at].direction) {
        None => Some(Direction::Ascending),
        Some(Direction::Ascending) => Some(Direction::Descending),
        Some(Direction::Descending) => None,
    };
    match (shift, at, next) {
        (true, Some(at), Some(direction)) => by[at].direction = direction,
        (true, Some(at), None) => {
            by.remove(at);
        }
        (true, None, _) => by.push(SortBy {
            col,
            direction: Direction::Ascending,
        }),
        (false, _, Some(direction)) => by = vec![SortBy { col, direction }],
        (false, _, None) => by.clear(),
    }
    by
}

/// What a value sorts by.
#[derive(Clone, PartialEq, Debug)]
pub enum Key {
    Bool(bool),
    Num(Num),
    Time(Time),
    Text(Box<Text>),
    /// Not readable as its type: after the values that are, by its text.
    Odd(Box<str>),
    Null,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Num {
    NegInf,
    Int(i64),
    Dec(Box<Dec>),
    PosInf,
}

/// A finite decimal as digits: no leading zeros in `int`, no trailing zeros in `frac`; zero
/// is not negative.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Dec {
    neg: bool,
    int: Box<str>,
    frac: Box<str>,
}

/// An instant in seconds and nanoseconds from 1970-01-01 UTC, or a time of day from midnight.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Time {
    NegInf,
    At(i64, u32),
    PosInf,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Text {
    /// Lower case, when it differs from `raw`.
    folded: Option<Box<str>>,
    raw: Box<str>,
}

impl Text {
    fn new(raw: &str) -> Self {
        let folded = if raw.is_ascii() {
            raw.bytes()
                .any(|byte| byte.is_ascii_uppercase())
                .then(|| raw.to_ascii_lowercase().into_boxed_str())
        } else {
            let lower = raw.to_lowercase();
            (lower != raw).then(|| lower.into_boxed_str())
        };
        Self {
            folded,
            raw: raw.into(),
        }
    }

    fn folded(&self) -> &str {
        self.folded.as_deref().unwrap_or(&self.raw)
    }
}

impl Ord for Text {
    fn cmp(&self, other: &Self) -> Ordering {
        self.folded()
            .cmp(other.folded())
            .then_with(|| self.raw.cmp(&other.raw))
    }
}

impl PartialOrd for Text {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Dec {
    fn from_int(value: i128) -> Self {
        Self {
            neg: value < 0,
            int: if value == 0 {
                "".into()
            } else {
                value.unsigned_abs().to_string().into()
            },
            frac: "".into(),
        }
    }

    fn magnitude(&self, other: &Self) -> Ordering {
        self.int
            .len()
            .cmp(&other.int.len())
            .then_with(|| self.int.cmp(&other.int))
            .then_with(|| self.frac.cmp(&other.frac))
    }
}

impl Ord for Dec {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.neg, other.neg) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => self.magnitude(other),
            (true, true) => other.magnitude(self),
        }
    }
}

impl PartialOrd for Dec {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Num {
    fn cmp(&self, other: &Self) -> Ordering {
        use Num::*;
        match (self, other) {
            (NegInf, NegInf) | (PosInf, PosInf) => Ordering::Equal,
            (NegInf, _) | (_, PosInf) => Ordering::Less,
            (_, NegInf) | (PosInf, _) => Ordering::Greater,
            (Int(a), Int(b)) => a.cmp(b),
            (Dec(a), Dec(b)) => a.cmp(b),
            (Int(a), Dec(b)) => self::Dec::from_int(i128::from(*a)).cmp(b),
            (Dec(a), Int(b)) => (**a).cmp(&self::Dec::from_int(i128::from(*b))),
        }
    }
}

impl PartialOrd for Num {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Key {
    /// What `value` sorts by.
    pub fn of(value: &Value) -> Self {
        match value {
            Value::Null => Key::Null,
            Value::Bool(value) => Key::Bool(*value),
            Value::Int(value) => Key::Num(Num::Int(*value)),
            Value::UInt(value) => Key::Num(match i64::try_from(*value) {
                Ok(value) => Num::Int(value),
                Err(_) => Num::Dec(Box::new(Dec::from_int(i128::from(*value)))),
            }),
            Value::Float32(value) => float(f64::from(*value), &value.to_string()),
            Value::Float64(value) => float(*value, &value.to_string()),
            Value::Decimal(text) => match number(text) {
                Some(num) => Key::Num(num),
                None => Key::Odd(text.as_str().into()),
            },
            Value::Date(text) | Value::Timestamp(text) | Value::TimestampTz(text) => {
                match instant(text) {
                    Some(time) => Key::Time(time),
                    None => Key::Odd(text.as_str().into()),
                }
            }
            Value::Time(text) => match time_of_day(text) {
                Some(time) => Key::Time(time),
                None => Key::Odd(text.as_str().into()),
            },
            Value::Text(text) | Value::Uuid(text) => Key::Text(Box::new(Text::new(text))),
            value => Key::Text(Box::new(Text::new(value_text(value, &mut String::new())))),
        }
    }

    /// Readable values first, by kind when a column holds more than one (SQLite).
    fn rank(&self) -> u8 {
        match self {
            Key::Bool(_) => 0,
            Key::Num(_) => 1,
            Key::Time(_) => 2,
            Key::Text(_) => 3,
            Key::Odd(_) => 4,
            Key::Null => 5,
        }
    }

    fn at_end(&self) -> bool {
        matches!(self, Key::Odd(_) | Key::Null)
    }
}

/// `a` against `b` in a column sorted `direction`: odd values and NULL stay at the end.
pub fn compare(a: &Key, b: &Key, direction: Direction) -> Ordering {
    if a.at_end() || b.at_end() {
        return match (a, b) {
            (Key::Odd(a), Key::Odd(b)) => a.cmp(b),
            _ => a.rank().cmp(&b.rank()),
        };
    }
    let order = match (a, b) {
        (Key::Bool(a), Key::Bool(b)) => a.cmp(b),
        (Key::Num(a), Key::Num(b)) => a.cmp(b),
        (Key::Time(a), Key::Time(b)) => a.cmp(b),
        (Key::Text(a), Key::Text(b)) => a.cmp(b),
        _ => a.rank().cmp(&b.rank()),
    };
    match direction {
        Direction::Ascending => order,
        Direction::Descending => order.reverse(),
    }
}

fn float(value: f64, text: &str) -> Key {
    if value.is_nan() {
        return Key::Odd("NaN".into());
    }
    if value.is_infinite() {
        return Key::Num(if value > 0. { Num::PosInf } else { Num::NegInf });
    }
    match number(text) {
        Some(num) => Key::Num(num),
        None => Key::Odd(text.into()),
    }
}

/// A decimal as the server writes it: a sign, digits, a point, an exponent; `Infinity` and
/// `-Infinity` of PostgreSQL. `None` for anything else, `NaN` too.
pub fn number(text: &str) -> Option<Num> {
    let text = text.trim();
    let (neg, rest) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    if rest.eq_ignore_ascii_case("infinity") || rest.eq_ignore_ascii_case("inf") {
        return Some(if neg { Num::NegInf } else { Num::PosInf });
    }
    let (mantissa, exponent) = match rest.find(['e', 'E']) {
        Some(at) => (&rest[..at], Some(&rest[at + 1..])),
        None => (rest, None),
    };
    let (int, frac) = match mantissa.split_once('.') {
        Some((int, frac)) => (int, frac),
        None => (mantissa, ""),
    };
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if (int.is_empty() && frac.is_empty()) || !digits(int) || !digits(frac) {
        return None;
    }
    let mut all = format!("{int}{frac}");
    let mut point = int.len() as i64;
    if let Some(exponent) = exponent {
        let shift: i64 = exponent.parse().ok()?;
        if shift.abs() > 10_000 {
            return None;
        }
        point += shift;
    }
    if point < 0 {
        all.insert_str(0, &"0".repeat(point.unsigned_abs() as usize));
        point = 0;
    }
    let point = point as usize;
    if point > all.len() {
        all.push_str(&"0".repeat(point - all.len()));
    }
    let int = all[..point].trim_start_matches('0');
    let frac = all[point..].trim_end_matches('0');
    if frac.is_empty() && int.len() <= 18 {
        let value: i64 = if int.is_empty() { 0 } else { int.parse().ok()? };
        return Some(Num::Int(if neg { -value } else { value }));
    }
    Some(Num::Dec(Box::new(Dec {
        neg: neg && !(int.is_empty() && frac.is_empty()),
        int: int.into(),
        frac: frac.into(),
    })))
}

/// A date or a timestamp as ISO text, with or without an offset; ` BC` of PostgreSQL, and its
/// `infinity` and `-infinity`.
pub fn instant(text: &str) -> Option<Time> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("infinity") || text.eq_ignore_ascii_case("+infinity") {
        return Some(Time::PosInf);
    }
    if text.eq_ignore_ascii_case("-infinity") {
        return Some(Time::NegInf);
    }
    let (text, bc) = match text.strip_suffix(" BC") {
        Some(text) => (text, true),
        None => (text, false),
    };
    let mut read = Reader::new(text);
    let negative_year = read.eat(b'-');
    let year = read.number(1, 9)?;
    read.expect(b'-')?;
    let month = read.number(2, 2)?;
    read.expect(b'-')?;
    let day = read.number(2, 2)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut year = year as i64;
    if negative_year {
        year = -year;
    }
    if bc {
        year = 1 - year;
    }
    let mut seconds = days_from_civil(year, month as u32, day as u32).checked_mul(86_400)?;
    let mut nanos = 0;
    if read.eat(b'T') || (read.peek() == Some(b' ') && read.next_is_digit(1)) {
        read.eat(b' ');
        let (clock, fraction) = clock(&mut read, 24)?;
        seconds += clock;
        nanos = fraction;
    }
    seconds -= offset(&mut read)?;
    read.end()?;
    Some(Time::At(seconds, nanos))
}

/// A time of day, with or without an offset; MySQL's `TIME` may be negative or past 24 hours.
pub fn time_of_day(text: &str) -> Option<Time> {
    let mut read = Reader::new(text.trim());
    let negative = read.eat(b'-');
    let (mut seconds, mut nanos) = clock(&mut read, 1_000)?;
    seconds -= offset(&mut read)?;
    read.end()?;
    if negative {
        seconds = -seconds;
        if nanos > 0 {
            seconds -= 1;
            nanos = 1_000_000_000 - nanos;
        }
    }
    Some(Time::At(seconds, nanos))
}

/// `HH:MM[:SS[.fraction]]`, hours under `hours`.
fn clock(read: &mut Reader, hours: u64) -> Option<(i64, u32)> {
    let hour = read.number(1, 4)?;
    read.expect(b':')?;
    let minute = read.number(2, 2)?;
    let mut second = 0;
    let mut nanos = 0;
    if read.eat(b':') {
        second = read.number(2, 2)?;
        if read.eat(b'.') {
            let digits = read.digits();
            if digits.is_empty() {
                return None;
            }
            let shown: String = digits.chars().take(9).collect();
            nanos = format!("{shown:0<9}").parse().ok()?;
        }
    }
    if hour > hours || minute > 59 || second > 60 {
        return None;
    }
    Some(((hour * 3_600 + minute * 60 + second) as i64, nanos))
}

/// Seconds east of UTC: `Z`, `+07`, `+07:00`, `+0700`, `-03:30`, `+05:53:28`, with or without
/// a space before it; none is 0.
fn offset(read: &mut Reader) -> Option<i64> {
    if read.rest().is_empty() {
        return Some(0);
    }
    read.eat(b' ');
    if read.eat(b'Z') {
        return Some(0);
    }
    let sign = if read.eat(b'+') {
        1
    } else if read.eat(b'-') {
        -1
    } else {
        return None;
    };
    let hours = read.number(2, 2)?;
    let mut minutes = 0;
    let mut seconds = 0;
    if read.eat(b':') || read.next_is_digit(0) {
        minutes = read.number(2, 2)?;
        if read.eat(b':') {
            seconds = read.number(2, 2)?;
        }
    }
    Some(sign * (hours * 3_600 + minutes * 60 + seconds) as i64)
}

/// Days from 1970-01-01 to the date of the proleptic Gregorian calendar (H. Hinnant).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let month = i64::from(month);
    let of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let of_era_days = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    era * 146_097 + of_era_days - 719_468
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            at: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn next_is_digit(&self, ahead: usize) -> bool {
        self.bytes
            .get(self.at + ahead)
            .is_some_and(u8::is_ascii_digit)
    }

    fn eat(&mut self, byte: u8) -> bool {
        let here = self.peek() == Some(byte);
        if here {
            self.at += 1;
        }
        here
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        self.eat(byte).then_some(())
    }

    fn digits(&mut self) -> &'a str {
        let start = self.at;
        while self.next_is_digit(0) {
            self.at += 1;
        }
        std::str::from_utf8(&self.bytes[start..self.at]).unwrap_or("")
    }

    /// Between `least` and `most` digits.
    fn number(&mut self, least: usize, most: usize) -> Option<u64> {
        let digits = self.digits();
        if digits.len() < least || digits.len() > most {
            return None;
        }
        digits.parse().ok()
    }

    fn rest(&self) -> &[u8] {
        &self.bytes[self.at..]
    }

    fn end(&self) -> Option<()> {
        self.rest().is_empty().then_some(())
    }
}

/// What the rows sort by: for each column of the sort, the key of every row from `from`.
pub type Keys = Vec<Vec<Key>>;

/// The keys of `rows`, as the cells show: `shown` holds the values of edited and saved cells,
/// by row as loaded and column.
pub fn keys(
    buffer: &ResultBuffer,
    rows: Range<usize>,
    by: &[SortBy],
    shown: &HashMap<(usize, usize), Value>,
) -> Keys {
    let likes: Vec<Option<Value>> = by
        .iter()
        .map(|sort| {
            shown
                .keys()
                .any(|&(_, col)| col == sort.col)
                .then(|| like(buffer, sort.col))
                .flatten()
        })
        .collect();
    let starts: Vec<usize> = rows.clone().step_by(CHUNK).collect();
    let parts: Vec<Keys> = starts
        .into_par_iter()
        .map(|start| {
            let end = (start + CHUNK).min(rows.end);
            let mut part: Keys = by.iter().map(|_| Vec::with_capacity(end - start)).collect();
            for (offset, row) in buffer.rows(start..end).iter().enumerate() {
                for ((column, sort), like) in part.iter_mut().zip(by).zip(&likes) {
                    let read = row.get(sort.col);
                    let key = match shown.get(&(start + offset, sort.col)) {
                        Some(Value::Text(text)) => typed(
                            read.filter(|read| **read != Value::Null).or(like.as_ref()),
                            text,
                        ),
                        Some(value) => Key::of(value),
                        None => read.map_or(Key::Null, Key::of),
                    };
                    column.push(key);
                }
            }
            part
        })
        .collect();
    let mut keys: Keys = by.iter().map(|_| Vec::with_capacity(rows.len())).collect();
    for part in parts {
        for (column, part) in keys.iter_mut().zip(part) {
            column.extend(part);
        }
    }
    keys
}

/// A value the column holds, for the kind of text typed into one of its NULL cells, and the
/// kind of a filter on it: its first value loaded that is not NULL.
pub fn like(buffer: &ResultBuffer, col: usize) -> Option<Value> {
    let mut start = 0;
    while start < buffer.len() {
        let end = (start + CHUNK).min(buffer.len());
        let rows = buffer.rows(start..end);
        let found = rows
            .iter()
            .filter_map(|row| row.get(col))
            .find(|value| **value != Value::Null);
        if let Some(value) = found {
            return Some(value.clone());
        }
        start = end;
    }
    None
}

/// The key of text typed into a cell: read as the kind of value `like` is when it can be, so a
/// number typed into a number column sorts as a number.
pub fn typed(like: Option<&Value>, text: &str) -> Key {
    let trimmed = text.trim();
    let read = match like {
        Some(
            Value::Int(_)
            | Value::UInt(_)
            | Value::Float32(_)
            | Value::Float64(_)
            | Value::Decimal(_),
        ) => number(trimmed).map(Key::Num),
        Some(Value::Date(_) | Value::Timestamp(_) | Value::TimestampTz(_)) => {
            instant(trimmed).map(Key::Time)
        }
        Some(Value::Time(_)) => time_of_day(trimmed).map(Key::Time),
        Some(Value::Bool(_)) => match trimmed.to_ascii_lowercase().as_str() {
            "true" | "t" | "1" => Some(Key::Bool(true)),
            "false" | "f" | "0" => Some(Key::Bool(false)),
            _ => None,
        },
        _ => None,
    };
    read.unwrap_or_else(|| Key::Text(Box::new(Text::new(text))))
}

/// `a` against `b`, rows as loaded, by the columns of `by` in turn.
fn rows<'k>(key: &impl Fn(usize, usize) -> &'k Key, by: &[SortBy], a: usize, b: usize) -> Ordering {
    for (column, sort) in by.iter().enumerate() {
        let order = compare(key(column, a), key(column, b), sort.direction);
        if order != Ordering::Equal {
            return order;
        }
    }
    Ordering::Equal
}

/// The rows `0..count` in the order of `by`; rows that tie keep the order they were loaded in.
pub fn order(keys: &Keys, by: &[SortBy], count: usize) -> Vec<u32> {
    order_rows(keys, by, (0..count as u32).collect())
}

/// `rows`, given in the order they were loaded, in the order of `by`: the rows a filter lets
/// through. `keys` holds the keys of every row up to the last of them.
pub fn order_rows(keys: &Keys, by: &[SortBy], mut rows: Vec<u32>) -> Vec<u32> {
    if by.is_empty() {
        return rows;
    }
    let key = |column: usize, row: usize| &keys[column][row];
    // Stable, as `sort_by`: rows that tie keep their order.
    rows.par_sort_by(|&a, &b| self::rows(&key, by, a as usize, b as usize));
    rows
}

/// `order`, of the rows before `from`, with the rows `from..from + new[0].len()` put in their
/// places. `new` holds their keys; a new row that ties with an older one goes after it.
pub fn merge(keys: &Keys, new: &Keys, by: &[SortBy], order: &[u32], from: usize) -> Vec<u32> {
    let count = new.first().map_or(0, Vec::len);
    let added = (from as u32..(from + count) as u32).collect();
    merge_rows(keys, new, by, order, from, added)
}

/// [`merge`] of the rows of `added` alone, in the order they were loaded: the new rows a filter
/// lets through. `new` holds the keys of every row from `from`.
pub fn merge_rows(
    keys: &Keys,
    new: &Keys,
    by: &[SortBy],
    order: &[u32],
    from: usize,
    mut added: Vec<u32>,
) -> Vec<u32> {
    if by.is_empty() {
        let mut out = order.to_vec();
        out.extend(added);
        return out;
    }
    let key = |column: usize, row: usize| {
        if row < from {
            &keys[column][row]
        } else {
            &new[column][row - from]
        }
    };
    added.par_sort_by(|&a, &b| rows(&key, by, a as usize, b as usize));
    let mut out = Vec::with_capacity(order.len() + added.len());
    let (mut old, mut fresh) = (order.iter().peekable(), added.into_iter().peekable());
    loop {
        match (old.peek(), fresh.peek()) {
            (Some(&&a), Some(&b)) => {
                if rows(&key, by, a as usize, b as usize) == Ordering::Greater {
                    out.push(b);
                    fresh.next();
                } else {
                    out.push(a);
                    old.next();
                }
            }
            (Some(&&a), None) => {
                out.push(a);
                old.next();
            }
            (None, Some(&b)) => {
                out.push(b);
                fresh.next();
            }
            (None, None) => break,
        }
    }
    out
}

/// Where each row as loaded shows: the inverse of `order`.
pub fn places(order: &[u32]) -> Vec<u32> {
    places_of(order, order.len())
}

/// The place of a row a filter keeps out.
pub const HIDDEN: u32 = u32::MAX;

/// Where each of the rows `0..count` shows: the inverse of `order`, [`HIDDEN`] for the rows it
/// leaves out.
pub fn places_of(order: &[u32], count: usize) -> Vec<u32> {
    let mut place = vec![HIDDEN; count];
    for (shown, &row) in order.iter().enumerate() {
        place[row as usize] = shown as u32;
    }
    place
}

#[cfg(test)]
mod tests {
    use super::*;
    use Direction::{Ascending, Descending};

    fn sorted(values: Vec<Value>, direction: Direction) -> Vec<Value> {
        let keys = vec![values.iter().map(Key::of).collect()];
        let by = [SortBy { col: 0, direction }];
        order(&keys, &by, values.len())
            .into_iter()
            .map(|row| values[row as usize].clone())
            .collect()
    }

    fn decimals(texts: &[&str]) -> Vec<Value> {
        texts
            .iter()
            .map(|text| Value::Decimal((*text).into()))
            .collect()
    }

    #[test]
    fn decimals_go_by_value_exactly() {
        let values = decimals(&[
            "10.5",
            "-0.001",
            "2",
            "99999999999999999999999999999999999999.00000000000000000001",
            "99999999999999999999999999999999999999",
            "0.1",
            "-12",
            "0.10",
            "-Infinity",
            "Infinity",
            "1e3",
            "-0",
        ]);
        let texts: Vec<String> = sorted(values, Ascending)
            .into_iter()
            .map(|value| match value {
                Value::Decimal(text) => text,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(
            texts,
            [
                "-Infinity",
                "-12",
                "-0.001",
                "-0",
                "0.1",
                "0.10",
                "2",
                "10.5",
                "1e3",
                "99999999999999999999999999999999999999",
                "99999999999999999999999999999999999999.00000000000000000001",
                "Infinity",
            ]
        );
    }

    #[test]
    fn numbers_of_other_kinds_go_by_value_together() {
        let values = vec![
            Value::Float64(2.5),
            Value::Int(-3),
            Value::UInt(u64::MAX),
            Value::Decimal("2.4999999999999999999".into()),
            Value::Float32(0.1),
            Value::Decimal("0.1".into()),
            Value::Int(i64::MAX),
        ];
        assert_eq!(
            sorted(values.clone(), Ascending),
            [
                values[1].clone(),
                values[4].clone(),
                values[5].clone(),
                values[3].clone(),
                values[0].clone(),
                values[6].clone(),
                values[2].clone(),
            ]
        );
    }

    #[test]
    fn nan_odd_values_and_null_stay_at_the_end() {
        let values = vec![
            Value::Null,
            Value::Float64(f64::NAN),
            Value::Float64(1.),
            Value::Decimal("NaN".into()),
            Value::Float64(f64::INFINITY),
            Value::Decimal("not a number".into()),
            Value::Float64(f64::NEG_INFINITY),
            Value::Int(5),
        ];
        let up = sorted(values.clone(), Ascending);
        let down = sorted(values.clone(), Descending);
        let tail = [
            Value::Float64(f64::NAN),
            Value::Decimal("NaN".into()),
            Value::Decimal("not a number".into()),
            Value::Null,
        ];
        assert_eq!(
            up[..4],
            [
                Value::Float64(f64::NEG_INFINITY),
                Value::Float64(1.),
                Value::Int(5),
                Value::Float64(f64::INFINITY),
            ]
        );
        assert_eq!(
            down[..4],
            [
                Value::Float64(f64::INFINITY),
                Value::Int(5),
                Value::Float64(1.),
                Value::Float64(f64::NEG_INFINITY),
            ]
        );
        for side in [&up, &down] {
            assert!(
                matches!(&side[4], Value::Float64(value) if value.is_nan())
                    && side[5..] == tail[1..],
                "{side:?}"
            );
        }
    }

    #[test]
    fn times_go_by_the_instant() {
        let stamps: Vec<Value> = [
            "2026-12-04 14:30:00+07",
            "2026-12-04 07:29:59.999999+00",
            "2026-12-04 08:00:00Z",
            "2026-12-04 14:30:00.0000000 +07:00",
            "infinity",
            "-infinity",
            "0044-03-15 12:00:00+00 BC",
            "10000-01-01 00:00:00+00",
            "2026-12-04T06:59:00-00:30",
        ]
        .iter()
        .map(|text| Value::TimestampTz((*text).into()))
        .collect();
        let texts: Vec<String> = sorted(stamps, Ascending)
            .into_iter()
            .map(|value| match value {
                Value::TimestampTz(text) => text,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(
            texts,
            [
                "-infinity",
                "0044-03-15 12:00:00+00 BC",
                "2026-12-04T06:59:00-00:30",
                "2026-12-04 07:29:59.999999+00",
                "2026-12-04 14:30:00+07",
                "2026-12-04 14:30:00.0000000 +07:00",
                "2026-12-04 08:00:00Z",
                "10000-01-01 00:00:00+00",
                "infinity",
            ]
        );

        let days = ["2026-12-04", "1999-01-31", "2026-02-28", "0001-01-01 BC"];
        let days: Vec<Value> = days
            .iter()
            .map(|text| Value::Date((*text).into()))
            .collect();
        assert_eq!(
            sorted(days.clone(), Ascending),
            [
                days[3].clone(),
                days[1].clone(),
                days[2].clone(),
                days[0].clone()
            ]
        );

        let times = [
            "14:30:00+07",
            "08:00:00",
            "-01:00:00",
            "838:59:59",
            "07:59:59.5",
        ];
        let times: Vec<Value> = times
            .iter()
            .map(|text| Value::Time((*text).into()))
            .collect();
        assert_eq!(
            sorted(times.clone(), Ascending),
            [
                times[2].clone(),
                times[0].clone(),
                times[4].clone(),
                times[1].clone(),
                times[3].clone()
            ]
        );
    }

    #[test]
    fn a_time_not_read_goes_after_the_others() {
        assert_eq!(instant("2026-13-01"), None);
        assert_eq!(instant("2026-12-04 25:00:00"), None);
        assert_eq!(instant("yesterday"), None);
        assert_eq!(instant("2026-12-04 14:30:00+7"), None);
        let values = vec![
            Value::Timestamp("someday".into()),
            Value::Timestamp("2026-12-04 14:30:00".into()),
            Value::Null,
            Value::Timestamp("2025-01-01 00:00:00".into()),
        ];
        assert_eq!(
            sorted(values.clone(), Descending),
            [
                values[1].clone(),
                values[3].clone(),
                values[0].clone(),
                values[2].clone()
            ]
        );
    }

    #[test]
    fn text_ignores_case_then_goes_by_it() {
        let texts = ["b", "B", "a", "Ä", "ä", "A", "ab", "Ab", "", "z"];
        let values: Vec<Value> = texts
            .iter()
            .map(|text| Value::Text((*text).into()))
            .collect();
        let order: Vec<String> = sorted(values, Ascending)
            .into_iter()
            .map(|value| match value {
                Value::Text(text) => text,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(order, ["", "A", "a", "Ab", "ab", "B", "b", "z", "Ä", "ä"]);
    }

    #[test]
    fn false_goes_before_true() {
        let values = vec![Value::Bool(true), Value::Null, Value::Bool(false)];
        assert_eq!(
            sorted(values.clone(), Ascending),
            [values[2].clone(), values[0].clone(), values[1].clone()]
        );
        assert_eq!(
            sorted(values.clone(), Descending),
            [values[0].clone(), values[2].clone(), values[1].clone()]
        );
    }

    #[test]
    fn rows_that_tie_keep_their_order_and_a_second_column_breaks_ties() {
        let rows = [
            ("open", 75),
            ("cancelled", 5),
            ("open", 980),
            ("Open", 75),
            ("cancelled", 5),
        ];
        let keys = vec![
            rows.iter()
                .map(|(status, _)| Key::of(&Value::Text((*status).into())))
                .collect(),
            rows.iter()
                .map(|(_, amount)| Key::of(&Value::Int(*amount)))
                .collect(),
        ];
        let by = [
            SortBy {
                col: 0,
                direction: Ascending,
            },
            SortBy {
                col: 1,
                direction: Descending,
            },
        ];
        assert_eq!(order(&keys, &by, rows.len()), [1, 4, 3, 2, 0]);
        assert_eq!(
            order(&vec![keys[1].clone()], &by[1..], rows.len()),
            [2, 0, 3, 1, 4]
        );
    }

    #[test]
    fn new_rows_merge_into_their_places() {
        let all = [5, 1, 9, 3, 7, 3, 1, 10];
        let keys_of = |values: &[i64]| -> Keys {
            vec![
                values
                    .iter()
                    .map(|value| Key::of(&Value::Int(*value)))
                    .collect(),
            ]
        };
        let by = [SortBy {
            col: 0,
            direction: Ascending,
        }];
        let old = keys_of(&all[..4]);
        let first = order(&old, &by, 4);
        let merged = merge(&old, &keys_of(&all[4..]), &by, &first, 4);
        assert_eq!(merged, order(&keys_of(&all), &by, all.len()));
        assert_eq!(
            merged,
            [1, 6, 3, 5, 0, 4, 2, 7],
            "a tie keeps the older row first"
        );
        assert_eq!(places(&merged), [4, 0, 6, 2, 5, 3, 1, 7]);
    }

    #[test]
    fn numbers_read_as_the_servers_write_them() {
        assert_eq!(number("007.50"), number("7.5"));
        assert_eq!(number("+1"), Some(Num::Int(1)));
        assert_eq!(number("-0.0"), Some(Num::Int(0)));
        assert_eq!(number(".5"), number("0.5"));
        assert_eq!(number("5."), Some(Num::Int(5)));
        assert_eq!(number("1.5E-2"), number("0.015"));
        for text in ["", "-", ".", "1.2.3", "1e", "1e99999", "abc", "1,5", "NaN"] {
            assert_eq!(number(text), None, "{text:?}");
        }
    }

    #[test]
    fn text_typed_into_a_cell_sorts_as_the_column_holds() {
        let int = Value::Int(5);
        assert_eq!(typed(Some(&int), " 12 "), Key::Num(Num::Int(12)));
        assert!(
            compare(
                &typed(Some(&int), "9"),
                &Key::of(&Value::Int(10)),
                Ascending
            )
            .is_lt(),
            "9 before 10, not after it as text"
        );
        assert_eq!(
            typed(Some(&Value::Decimal("1.50".into())), "2.25"),
            Key::of(&Value::Decimal("2.25".into()))
        );
        assert_eq!(
            typed(
                Some(&Value::TimestampTz("2026-03-01 10:00:00+07".into())),
                "2026-03-01T03:00:00Z"
            ),
            Key::of(&Value::TimestampTz("2026-03-01 10:00:00+07:00".into()))
        );
        assert_eq!(
            typed(Some(&Value::Time("10:00:00".into())), "09:30"),
            Key::Time(time_of_day("09:30").unwrap())
        );
        assert_eq!(typed(Some(&Value::Bool(true)), "FALSE"), Key::Bool(false));
        assert_eq!(typed(Some(&Value::Bool(true)), "t"), Key::Bool(true));
        // What does not read as the column's kind, and text columns, sort as text.
        assert_eq!(
            typed(Some(&int), "n/a"),
            Key::of(&Value::Text("n/a".into()))
        );
        assert_eq!(
            typed(Some(&Value::Text("x".into())), "12"),
            Key::of(&Value::Text("12".into()))
        );
        assert_eq!(typed(None, "12"), Key::of(&Value::Text("12".into())));
    }
}
