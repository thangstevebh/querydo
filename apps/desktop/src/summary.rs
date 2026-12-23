//! The figures of a block of cells: Count, then Sum, Avg, Min and Max of the numbers, or the
//! earliest and latest time. Numbers are added exactly, as the text the grid shows, so a `numeric`
//! column sums to what the server's `sum()` gives.

use std::cmp::Ordering;

use chrono::{DateTime, FixedOffset};
use qd_core::{Value, value_text};

/// What the bar says of a block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// Every cell of the block, NULL or not.
    pub cells: usize,
    /// The cells with a value: NULL is not counted, as `count(column)`.
    pub count: usize,
    pub numbers: Option<Numbers>,
    /// With numbers, the cells with a value that is not one.
    pub not_numbers: usize,
    /// Without numbers, when every value is a time of one kind: the earliest and the latest.
    pub times: Option<(String, String)>,
}

/// Sum, Min and Max as the grid writes numbers; Avg to 4 places, without trailing zeros.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Numbers {
    pub sum: String,
    pub avg: String,
    pub min: String,
    pub max: String,
}

/// Takes the cells of a block one at a time; `None` is a cell with no value yet (a new row's,
/// left to the server), counted as NULL is.
#[derive(Default)]
pub struct Tally {
    cells: usize,
    count: usize,
    numbers: usize,
    sum: Dec,
    min: Option<(Dec, String)>,
    max: Option<(Dec, String)>,
    times: Times,
    /// Reused for every number, so a million cells do not cost a million allocations.
    scratch: Dec,
    text: String,
}

#[derive(Default)]
enum Times {
    #[default]
    None,
    Seen {
        kind: TimeKind,
        earliest: Moment,
        latest: Moment,
    },
    /// A value that is not a time, or times of two kinds.
    Mixed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimeKind {
    Date,
    Time,
    Timestamp,
    TimestampTz,
}

/// A time as the grid shows it; with an offset, the instant it names, when it reads as one.
struct Moment {
    text: String,
    at: Option<DateTime<FixedOffset>>,
}

impl Moment {
    fn before(&self, text: &str, at: Option<&DateTime<FixedOffset>>) -> bool {
        match (at, &self.at) {
            (Some(at), Some(this)) => at < this,
            _ => text < self.text.as_str(),
        }
    }

    fn after(&self, text: &str, at: Option<&DateTime<FixedOffset>>) -> bool {
        match (at, &self.at) {
            (Some(at), Some(this)) => at > this,
            _ => text > self.text.as_str(),
        }
    }

    fn set(&mut self, text: &str, at: Option<DateTime<FixedOffset>>) {
        self.text.clear();
        self.text.push_str(text);
        self.at = at;
    }
}

impl Tally {
    pub fn add(&mut self, value: Option<&Value>) {
        self.cells += 1;
        let Some(value) = value.filter(|value| !matches!(value, Value::Null)) else {
            return;
        };
        self.count += 1;
        let number = match value {
            Value::Int(n) => {
                self.scratch.set_int(*n < 0, u128::from(n.unsigned_abs()));
                true
            }
            Value::UInt(n) => {
                self.scratch.set_int(false, u128::from(*n));
                true
            }
            Value::Float32(v) if v.is_finite() => {
                self.scratch.parse(value_text(value, &mut self.text))
            }
            Value::Float64(v) if v.is_finite() => {
                self.scratch.parse(value_text(value, &mut self.text))
            }
            Value::Decimal(text) => self.scratch.parse(text),
            _ => false,
        };
        if number {
            self.number(value);
        } else {
            self.time(value);
        }
    }

    fn number(&mut self, value: &Value) {
        self.numbers += 1;
        self.sum.add(&mut self.scratch);
        let Self {
            min,
            max,
            scratch,
            text,
            ..
        } = self;
        for (kept, wanted) in [(min, Ordering::Less), (max, Ordering::Greater)] {
            match kept {
                Some((dec, shown)) => {
                    if Dec::compare(scratch, dec) == wanted {
                        dec.clone_from(scratch);
                        shown.clear();
                        shown.push_str(value_text(value, text));
                    }
                }
                None => *kept = Some((scratch.clone(), value_text(value, text).to_owned())),
            }
        }
    }

    fn time(&mut self, value: &Value) {
        let (kind, text) = match value {
            Value::Date(text) => (TimeKind::Date, text),
            Value::Time(text) => (TimeKind::Time, text),
            Value::Timestamp(text) => (TimeKind::Timestamp, text),
            Value::TimestampTz(text) => (TimeKind::TimestampTz, text),
            _ => {
                self.times = Times::Mixed;
                return;
            }
        };
        let at = (kind == TimeKind::TimestampTz)
            .then(|| instant(text))
            .flatten();
        match &mut self.times {
            Times::Mixed => {}
            Times::None => {
                let moment = || Moment {
                    text: text.clone(),
                    at,
                };
                self.times = Times::Seen {
                    kind,
                    earliest: moment(),
                    latest: moment(),
                };
            }
            Times::Seen {
                kind: seen,
                earliest,
                latest,
            } => {
                if *seen != kind {
                    self.times = Times::Mixed;
                    return;
                }
                if earliest.before(text, at.as_ref()) {
                    earliest.set(text, at);
                }
                if latest.after(text, at.as_ref()) {
                    latest.set(text, at);
                }
            }
        }
    }

    pub fn finish(self) -> Summary {
        let numbers = match (self.min, self.max) {
            (Some((_, min)), Some((_, max))) if self.numbers > 0 => Some(Numbers {
                sum: self.sum.text(),
                avg: self.sum.average(self.numbers),
                min,
                max,
            }),
            _ => None,
        };
        let times = match self.times {
            Times::Seen {
                earliest, latest, ..
            } if numbers.is_none() && self.count > 0 => Some((earliest.text, latest.text)),
            _ => None,
        };
        Summary {
            cells: self.cells,
            count: self.count,
            not_numbers: if numbers.is_some() {
                self.count - self.numbers
            } else {
                0
            },
            numbers,
            times,
        }
    }
}

/// The figures of `values`, for tests and small blocks.
pub fn summarize<'a>(values: impl IntoIterator<Item = Option<&'a Value>>) -> Summary {
    let mut tally = Tally::default();
    for value in values {
        tally.add(value);
    }
    tally.finish()
}

/// PostgreSQL writes `2026-01-01 00:00:00+07`, SQL Server `2026-01-01 00:00:00.0000000 +07:00`.
fn instant(text: &str) -> Option<DateTime<FixedOffset>> {
    let sign = text.rfind(['+', '-']).filter(|&at| at > 10)?;
    let (when, offset) = text.split_at(sign);
    let joined = format!("{}{offset}", when.trim_end());
    DateTime::parse_from_str(&joined, "%Y-%m-%d %H:%M:%S%.f%#z").ok()
}

const BASE: u64 = 1_000_000_000;

/// A decimal held exactly: `limbs` (base 10⁹, lowest first, no zero limb on top) over
/// `10^scale`. Zero has no limbs and is never negative.
#[derive(Clone, Debug, Default)]
struct Dec {
    neg: bool,
    limbs: Vec<u32>,
    scale: u32,
}

impl Dec {
    fn set_int(&mut self, neg: bool, mut n: u128) {
        self.limbs.clear();
        self.scale = 0;
        while n > 0 {
            self.limbs.push((n % u128::from(BASE)) as u32);
            n /= u128::from(BASE);
        }
        self.neg = neg && !self.limbs.is_empty();
    }

    /// Reads `-12.30`, `.5`, `1e+15`, `2.5E-7`; `false` for anything else, as `NaN` and
    /// `Infinity`.
    fn parse(&mut self, text: &str) -> bool {
        self.limbs.clear();
        self.scale = 0;
        self.neg = false;
        let bytes = text.as_bytes();
        let (neg, mut at) = match bytes.first() {
            Some(b'-') => (true, 1),
            Some(b'+') => (false, 1),
            _ => (false, 0),
        };
        let (mut digits, mut point, mut scale) = (0_usize, false, 0_i64);
        let (mut chunk, mut chunk_digits) = (0_u32, 0_u32);
        while let Some(&byte) = bytes.get(at) {
            match byte {
                b'0'..=b'9' => {
                    chunk = chunk * 10 + u32::from(byte - b'0');
                    chunk_digits += 1;
                    if chunk_digits == 9 {
                        self.mul_add(BASE as u32, chunk);
                        (chunk, chunk_digits) = (0, 0);
                    }
                    digits += 1;
                    scale += i64::from(point);
                }
                b'.' if !point => point = true,
                b'e' | b'E' => break,
                _ => return false,
            }
            at += 1;
        }
        if digits == 0 {
            return false;
        }
        if chunk_digits > 0 {
            self.mul_add(10_u32.pow(chunk_digits), chunk);
        }
        if at < bytes.len() {
            let Ok(exponent) = text[at + 1..].parse::<i64>() else {
                return false;
            };
            scale -= exponent;
        }
        if scale < 0 {
            if scale < -100_000 {
                return false;
            }
            self.raise(scale.unsigned_abs() as u32);
            scale = 0;
        }
        let Ok(scale) = u32::try_from(scale) else {
            return false;
        };
        self.scale = scale;
        self.neg = neg && !self.limbs.is_empty();
        true
    }

    fn mul_add(&mut self, by: u32, add: u32) {
        let mut carry = u64::from(add);
        for limb in &mut self.limbs {
            let value = u64::from(*limb) * u64::from(by) + carry;
            *limb = (value % BASE) as u32;
            carry = value / BASE;
        }
        while carry > 0 {
            self.limbs.push((carry % BASE) as u32);
            carry /= BASE;
        }
    }

    /// Multiplies by `10^digits`.
    fn raise(&mut self, mut digits: u32) {
        if self.limbs.is_empty() {
            return;
        }
        while digits > 0 {
            let step = digits.min(9);
            self.mul_add(10_u32.pow(step), 0);
            digits -= step;
        }
    }

    fn rescale(&mut self, scale: u32) {
        if scale > self.scale {
            self.raise(scale - self.scale);
            self.scale = scale;
        }
    }

    /// The two at the larger of their scales.
    fn align(a: &mut Dec, b: &mut Dec) {
        let scale = a.scale.max(b.scale);
        a.rescale(scale);
        b.rescale(scale);
    }

    /// Adds `other`, which may come back at a larger scale.
    fn add(&mut self, other: &mut Dec) {
        Self::align(self, other);
        if self.neg == other.neg || other.limbs.is_empty() {
            add_limbs(&mut self.limbs, &other.limbs);
        } else if self.limbs.is_empty() {
            self.limbs.clone_from(&other.limbs);
            self.neg = other.neg;
        } else {
            match compare_limbs(&self.limbs, &other.limbs) {
                Ordering::Less => {
                    let mut limbs = other.limbs.clone();
                    sub_limbs(&mut limbs, &self.limbs);
                    self.limbs = limbs;
                    self.neg = other.neg;
                }
                _ => sub_limbs(&mut self.limbs, &other.limbs),
            }
        }
        if self.limbs.is_empty() {
            self.neg = false;
        }
    }

    fn compare(a: &mut Dec, b: &mut Dec) -> Ordering {
        Self::align(a, b);
        match (a.neg, b.neg) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => compare_limbs(&a.limbs, &b.limbs),
            (true, true) => compare_limbs(&b.limbs, &a.limbs),
        }
    }

    /// Divides by `by`, dropping the remainder, which it gives back.
    fn divide(&mut self, by: u64) -> u64 {
        let mut rest: u128 = 0;
        for limb in self.limbs.iter_mut().rev() {
            let value = rest * u128::from(BASE) + u128::from(*limb);
            *limb = (value / u128::from(by)) as u32;
            rest = value % u128::from(by);
        }
        trim(&mut self.limbs);
        rest as u64
    }

    fn text(&self) -> String {
        let mut digits = String::new();
        if let Some((top, rest)) = self.limbs.split_last() {
            digits.push_str(&top.to_string());
            for limb in rest.iter().rev() {
                digits.push_str(&format!("{limb:09}"));
            }
        } else {
            digits.push('0');
        }
        let scale = self.scale as usize;
        if digits.len() <= scale {
            digits.insert_str(0, &"0".repeat(scale + 1 - digits.len()));
        }
        if scale > 0 {
            digits.insert(digits.len() - scale, '.');
        }
        if self.neg {
            digits.insert(0, '-');
        }
        digits
    }

    /// The mean of `count` numbers summing to this, to 4 places, half away from zero, without
    /// trailing zeros.
    fn average(&self, count: usize) -> String {
        let mut mean = self.clone();
        // One place past the four kept, so the division's dropped remainder cannot round.
        mean.rescale(5);
        mean.divide(count as u64);
        let mut drop = mean.scale - 4;
        while drop > 1 {
            let step = (drop - 1).min(9);
            mean.divide(10_u64.pow(step));
            drop -= step;
        }
        if mean.divide(10) >= 5 {
            add_limbs(&mut mean.limbs, &[1]);
        }
        mean.scale = 4;
        if mean.limbs.is_empty() {
            mean.neg = false;
        }
        let text = mean.text();
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

fn add_limbs(to: &mut Vec<u32>, add: &[u32]) {
    if to.len() < add.len() {
        to.resize(add.len(), 0);
    }
    let mut carry = 0_u64;
    for (at, limb) in to.iter_mut().enumerate() {
        let value = u64::from(*limb) + u64::from(add.get(at).copied().unwrap_or(0)) + carry;
        *limb = (value % BASE) as u32;
        carry = value / BASE;
        if carry == 0 && at >= add.len() {
            break;
        }
    }
    if carry > 0 {
        to.push(carry as u32);
    }
}

/// `from` minus `take`, which is not larger.
fn sub_limbs(from: &mut Vec<u32>, take: &[u32]) {
    let mut borrow = 0_i64;
    for (at, limb) in from.iter_mut().enumerate() {
        let mut value = i64::from(*limb) - i64::from(take.get(at).copied().unwrap_or(0)) - borrow;
        borrow = 0;
        if value < 0 {
            value += BASE as i64;
            borrow = 1;
        }
        *limb = value as u32;
        if borrow == 0 && at >= take.len() {
            break;
        }
    }
    trim(from);
}

fn compare_limbs(a: &[u32], b: &[u32]) -> Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

fn trim(limbs: &mut Vec<u32>) {
    while limbs.last() == Some(&0) {
        limbs.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decimal(text: &str) -> Value {
        Value::Decimal(text.into())
    }

    fn of(values: &[Value]) -> Summary {
        summarize(values.iter().map(Some))
    }

    fn numbers(values: &[Value]) -> Numbers {
        of(values).numbers.expect("numbers")
    }

    #[test]
    fn decimals_add_to_the_last_digit() {
        let values: Vec<Value> = [
            "4316258.28",
            "4288649.73",
            "4285807.25",
            "4222551.29",
            "4123133.26",
            "4095792.09",
            "4095480.64",
            "4010419.57",
        ]
        .into_iter()
        .map(decimal)
        .collect();
        let summary = of(&values);
        assert_eq!(summary.cells, 8);
        assert_eq!(summary.count, 8);
        assert_eq!(summary.not_numbers, 0);
        assert_eq!(
            summary.numbers,
            Some(Numbers {
                sum: "33438092.11".into(),
                avg: "4179761.5138".into(),
                min: "4010419.57".into(),
                max: "4316258.28".into(),
            })
        );
        // A float would print 0.30000000000000004.
        assert_eq!(numbers(&[decimal("0.1"), decimal("0.2")]).sum, "0.3");
    }

    #[test]
    fn numbers_past_any_machine_word_stay_exact() {
        let big = "9".repeat(60) + "." + &"9".repeat(30);
        let sum = numbers(&[decimal(&big), decimal(&format!("0.{}1", "0".repeat(29)))]).sum;
        assert_eq!(sum, format!("1{}.{}", "0".repeat(60), "0".repeat(30)));
        let max = i64::MAX;
        let ints = numbers(&[Value::Int(max), Value::Int(max), Value::UInt(u64::MAX)]);
        assert_eq!(
            ints.sum,
            (2 * i128::from(max) + i128::from(u64::MAX)).to_string()
        );
        assert_eq!(ints.min, max.to_string());
        assert_eq!(ints.max, u64::MAX.to_string());
        let negatives = numbers(&[Value::Int(i64::MIN), Value::Int(i64::MIN)]);
        assert_eq!(negatives.sum, (2 * i128::from(i64::MIN)).to_string());
    }

    #[test]
    fn signs_cancel_and_cross() {
        let crossing = numbers(&[decimal("5.50"), decimal("-7.25"), decimal("1.75")]);
        assert_eq!(crossing.sum, "0.00");
        assert_eq!(crossing.avg, "0");
        assert_eq!(crossing.min, "-7.25");
        assert_eq!(crossing.max, "5.50");
        let below = numbers(&[decimal("1"), decimal("-1000000000.5")]);
        assert_eq!(below.sum, "-999999999.5");
        assert_eq!(below.avg, "-499999999.75");
        assert_eq!(numbers(&[decimal("-0.00005"), decimal("0")]).avg, "0");
    }

    #[test]
    fn the_sum_keeps_the_largest_scale_and_min_max_their_own_text() {
        let mixed = numbers(&[Value::Int(289), decimal("361204.18"), decimal("12.5")]);
        assert_eq!(mixed.sum, "361505.68");
        assert_eq!(mixed.min, "12.5");
        assert_eq!(mixed.max, "361204.18");
        let same = numbers(&[decimal("12.00"), decimal("12")]);
        assert_eq!(same.min, "12.00");
        assert_eq!(same.max, "12.00");
    }

    #[test]
    fn the_average_has_four_places_rounded_half_away_from_zero() {
        assert_eq!(numbers(&[decimal("2731.40")]).avg, "2731.4");
        assert_eq!(
            numbers(&[Value::Int(1), Value::Int(0), Value::Int(0)]).avg,
            "0.3333"
        );
        assert_eq!(
            numbers(&[Value::Int(2), Value::Int(0), Value::Int(0)]).avg,
            "0.6667"
        );
        assert_eq!(numbers(&[decimal("0.00005")]).avg, "0.0001");
        assert_eq!(numbers(&[decimal("0.00004999")]).avg, "0");
        assert_eq!(numbers(&[decimal("-0.00005")]).avg, "-0.0001");
        assert_eq!(numbers(&[Value::Int(10), Value::Int(20)]).avg, "15");
        let fine = numbers(&[decimal("1.123456789012345678901234567890")]);
        assert_eq!(fine.avg, "1.1235");
    }

    #[test]
    fn floats_add_as_the_grid_shows_them() {
        let sum = numbers(&[Value::Float64(0.1), Value::Float64(0.2)]).sum;
        assert_eq!(sum, "0.3");
        let float32 = numbers(&[Value::Float32(0.1), Value::Float32(0.2)]).sum;
        assert_eq!(float32, "0.3");
        let large = numbers(&[Value::Float64(1e15), Value::Float64(1.0)]);
        assert_eq!(large.sum, "1000000000000001");
        assert_eq!(large.max, "1e+15");
        let small = numbers(&[Value::Float64(2.5e-7), Value::Float64(1e-7)]);
        assert_eq!(small.sum, "0.00000035");
        assert_eq!(small.min, "1e-07");
    }

    #[test]
    fn null_is_not_counted_and_other_values_are_not_numbers() {
        let summary = of(&[
            decimal("12.00"),
            decimal("980.00"),
            Value::Null,
            Value::Text("n/a".into()),
            Value::Int(5),
        ]);
        assert_eq!(summary.cells, 5);
        assert_eq!(summary.count, 4);
        assert_eq!(summary.not_numbers, 1);
        let numbers = summary.numbers.expect("numbers");
        assert_eq!(numbers.sum, "997.00");
        assert_eq!(numbers.avg, "332.3333");
        assert_eq!(summarize([None, Some(&Value::Int(1))]).cells, 2);
        assert_eq!(summarize([None, Some(&Value::Int(1))]).count, 1);
    }

    #[test]
    fn nan_and_infinity_are_counted_not_added() {
        let summary = of(&[
            Value::Float64(f64::NAN),
            Value::Float64(f64::INFINITY),
            Value::Float32(f32::NEG_INFINITY),
            decimal("NaN"),
            decimal("Infinity"),
            decimal("-Infinity"),
            Value::Int(4),
        ]);
        assert_eq!(summary.count, 7);
        assert_eq!(summary.not_numbers, 6);
        assert_eq!(summary.numbers.expect("numbers").sum, "4");
    }

    #[test]
    fn text_alone_has_only_a_count() {
        let summary = of(&[
            Value::Text("SG".into()),
            Value::Null,
            Value::Bool(true),
            Value::Uuid("8c2f…".into()),
        ]);
        assert_eq!(summary.count, 3);
        assert_eq!(summary.numbers, None);
        assert_eq!(summary.times, None);
        assert_eq!(summary.not_numbers, 0);
        assert_eq!(of(&[Value::Null, Value::Null]).count, 0);
        assert_eq!(of(&[]).cells, 0);
    }

    #[test]
    fn times_have_the_earliest_and_the_latest() {
        let dates = of(&[
            Value::Date("2026-03-01".into()),
            Value::Null,
            Value::Date("2025-12-31".into()),
            Value::Date("2026-01-15".into()),
        ]);
        assert_eq!(
            dates.times,
            Some(("2025-12-31".into(), "2026-03-01".into()))
        );
        assert_eq!(dates.count, 3);
        let fractions = of(&[
            Value::Time("10:00:00.5".into()),
            Value::Time("10:00:00".into()),
            Value::Time("09:59:59.999".into()),
        ]);
        assert_eq!(
            fractions.times,
            Some(("09:59:59.999".into(), "10:00:00.5".into()))
        );
    }

    #[test]
    fn times_with_an_offset_compare_as_instants() {
        let postgres = of(&[
            Value::TimestampTz("2026-01-01 08:00:00+07".into()),
            Value::TimestampTz("2026-01-01 02:00:00+00".into()),
            Value::TimestampTz("2026-01-01 06:30:00+05:30".into()),
        ]);
        // 01:00, 02:00 and 01:00 UTC.
        assert_eq!(
            postgres.times,
            Some((
                "2026-01-01 08:00:00+07".into(),
                "2026-01-01 02:00:00+00".into()
            ))
        );
        let sqlserver = of(&[
            Value::TimestampTz("2026-01-01 09:00:00.0000000 +07:00".into()),
            Value::TimestampTz("2026-01-01 01:30:00.0000000 -01:00".into()),
        ]);
        assert_eq!(
            sqlserver.times,
            Some((
                "2026-01-01 09:00:00.0000000 +07:00".into(),
                "2026-01-01 01:30:00.0000000 -01:00".into()
            ))
        );
    }

    #[test]
    fn times_of_two_kinds_or_with_numbers_are_counted_only() {
        let kinds = of(&[
            Value::Date("2026-01-01".into()),
            Value::Timestamp("2026-01-01 00:00:00".into()),
        ]);
        assert_eq!((kinds.count, kinds.times), (2, None));
        let with_text = of(&[Value::Date("2026-01-01".into()), Value::Text("x".into())]);
        assert_eq!(with_text.times, None);
        let with_number = of(&[Value::Date("2026-01-01".into()), Value::Int(3)]);
        assert_eq!(with_number.times, None);
        assert_eq!(with_number.not_numbers, 1);
        assert_eq!(with_number.numbers.expect("numbers").sum, "3");
    }

    #[test]
    fn text_that_is_no_number_is_refused() {
        let mut dec = Dec::default();
        for text in [
            "", "-", ".", "1.2.3", "1,000", " 1", "1 ", "0x10", "1e", "1e+", "NaN", "--1",
        ] {
            assert!(!dec.parse(text), "{text:?}");
        }
        for (text, shown) in [
            ("+5", "5"),
            (".5", "0.5"),
            ("5.", "5"),
            ("-0", "0"),
            ("-0.00", "0.00"),
            ("007.10", "7.10"),
            ("1E3", "1000"),
            ("12.5e-3", "0.0125"),
        ] {
            assert!(dec.parse(text), "{text:?}");
            assert_eq!(dec.text(), shown, "{text:?}");
        }
    }

    #[test]
    fn a_million_cells_add_in_well_under_the_half_second() {
        let values: Vec<Value> = (0..1_000_000)
            .map(|n| decimal(&format!("{}.{:02}", n % 50_000, n % 100)))
            .collect();
        let started = std::time::Instant::now();
        let summary = of(&values);
        let took = started.elapsed();
        assert_eq!(summary.count, 1_000_000);
        let expected: i128 = (0..1_000_000_i128)
            .map(|n| (n % 50_000) * 100 + n % 100)
            .sum();
        let numbers = summary.numbers.expect("numbers");
        assert_eq!(
            numbers.sum,
            format!("{}.{:02}", expected / 100, expected % 100)
        );
        // Debug builds run several times slower than the app.
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    }
}
