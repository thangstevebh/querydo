use std::fmt::{self, Write as _};
use std::str::FromStr;

use crate::Value;

/// The text of a value as psql prints it, except `Bool`, which is `true` or `false` rather than
/// `t` or `f`, since only PostgreSQL spells it that way. `Null` is `NULL`, as inside an array.
///
/// Values held as text are borrowed; the others are written into `scratch`, which is reused so a
/// million numbers do not cost a million allocations.
pub fn value_text<'a>(value: &'a Value, scratch: &'a mut String) -> &'a str {
    if let Some(text) = borrowed(value) {
        return text;
    }
    scratch.clear();
    push(value, scratch);
    scratch
}

fn borrowed(value: &Value) -> Option<&str> {
    match value {
        Value::Null => Some("NULL"),
        Value::Bool(true) => Some("true"),
        Value::Bool(false) => Some("false"),
        Value::Decimal(text)
        | Value::Text(text)
        | Value::Date(text)
        | Value::Time(text)
        | Value::Timestamp(text)
        | Value::TimestampTz(text)
        | Value::Uuid(text)
        | Value::Json(text) => Some(text),
        Value::Other(other) => Some(&other.text),
        _ => None,
    }
}

fn push(value: &Value, out: &mut String) {
    match value {
        Value::Int(n) => {
            let _ = write!(out, "{n}");
        }
        Value::UInt(n) => {
            let _ = write!(out, "{n}");
        }
        Value::Float32(v) => push_float(out, *v),
        Value::Float64(v) => push_float(out, *v),
        Value::Bytes(bytes) => push_bytes(out, bytes),
        Value::Array(items) => push_array(out, items),
        Value::Null
        | Value::Bool(_)
        | Value::Decimal(_)
        | Value::Text(_)
        | Value::Date(_)
        | Value::Time(_)
        | Value::Timestamp(_)
        | Value::TimestampTz(_)
        | Value::Uuid(_)
        | Value::Json(_)
        | Value::Other(_) => out.push_str(borrowed(value).unwrap_or_default()),
    }
}

trait Float: Copy + PartialEq + fmt::LowerExp + FromStr {
    /// psql writes `d.ddde±XX` from this decimal exponent up: 15 for `float8`, 6 for `float4`.
    const FIXED_BELOW: i32;
    /// Significant digits that always read back to the same value.
    const MAX_DIGITS: usize;

    fn is_nan(self) -> bool;
    fn is_infinite(self) -> bool;
    fn is_sign_negative(self) -> bool;
    fn abs(self) -> Self;
    fn binary(self) -> Binary;
}

impl Float for f64 {
    const FIXED_BELOW: i32 = 15;
    const MAX_DIGITS: usize = 17;

    fn is_nan(self) -> bool {
        self.is_nan()
    }

    fn is_infinite(self) -> bool {
        self.is_infinite()
    }

    fn is_sign_negative(self) -> bool {
        self.is_sign_negative()
    }

    fn abs(self) -> Self {
        self.abs()
    }

    fn binary(self) -> Binary {
        let bits = self.to_bits();
        Binary::new(
            bits & ((1 << 52) - 1),
            ((bits >> 52) & 0x7ff) as i32,
            52,
            1075,
        )
    }
}

impl Float for f32 {
    const FIXED_BELOW: i32 = 6;
    const MAX_DIGITS: usize = 9;

    fn is_nan(self) -> bool {
        self.is_nan()
    }

    fn is_infinite(self) -> bool {
        self.is_infinite()
    }

    fn is_sign_negative(self) -> bool {
        self.is_sign_negative()
    }

    fn abs(self) -> Self {
        self.abs()
    }

    fn binary(self) -> Binary {
        let bits = self.to_bits();
        Binary::new(
            u64::from(bits & ((1 << 23) - 1)),
            ((bits >> 23) & 0xff) as i32,
            23,
            150,
        )
    }
}

/// PostgreSQL 12+ float text: the shortest digits that read back to the same value, fixed-point
/// when the decimal exponent is in `-4..FIXED_BELOW`, else `d.ddde±XX`.
fn push_float<F: Float>(out: &mut String, value: F) {
    if value.is_nan() {
        out.push_str("NaN");
        return;
    }
    if value.is_sign_negative() {
        out.push('-');
    }
    if value.is_infinite() {
        out.push_str("Infinity");
        return;
    }
    let value = value.abs();
    let binary = value.binary();
    let mut sci = binary.half_even(Ascii::format(format_args!("{value:e}")));
    if binary.is_midpoint(sci.as_str()) {
        // Rust's shortest form may sit exactly halfway to the next float, which reads back to
        // this one by round-half-even. PostgreSQL's Ryu leaves those bounds out and takes more
        // digits; do the same, so the text matches psql.
        for precision in significant_digits(sci.as_str())..F::MAX_DIGITS {
            let longer = binary.half_even(Ascii::format(format_args!("{value:.precision$e}")));
            if longer.as_str().parse::<F>().ok() == Some(value)
                && !binary.is_midpoint(longer.as_str())
            {
                sci = longer;
                break;
            }
        }
    }
    let (mantissa, exponent) = split_sci(sci.as_str());
    let (first, rest) = mantissa.split_at(1);
    let rest = rest.strip_prefix('.').unwrap_or(rest).trim_end_matches('0');

    if !(-4..F::FIXED_BELOW).contains(&exponent) {
        out.push_str(first);
        if !rest.is_empty() {
            out.push('.');
            out.push_str(rest);
        }
        let sign = if exponent < 0 { '-' } else { '+' };
        let _ = write!(out, "e{sign}{:02}", exponent.unsigned_abs());
    } else if exponent < 0 {
        out.push_str("0.");
        zeros(out, exponent.unsigned_abs() as usize - 1);
        out.push_str(first);
        out.push_str(rest);
    } else {
        let whole = exponent as usize;
        out.push_str(first);
        if rest.len() <= whole {
            out.push_str(rest);
            zeros(out, whole - rest.len());
        } else {
            out.push_str(&rest[..whole]);
            out.push('.');
            out.push_str(&rest[whole..]);
        }
    }
}

/// `1.234e5` as (`1.234`, 5).
fn split_sci(sci: &str) -> (&str, i32) {
    let (mantissa, exponent) = sci.split_once('e').unwrap_or((sci, "0"));
    (mantissa, exponent.parse().unwrap_or(0))
}

fn significant_digits(sci: &str) -> usize {
    split_sci(sci).0.bytes().filter(u8::is_ascii_digit).count()
}

fn zeros(out: &mut String, count: usize) {
    out.extend(std::iter::repeat_n('0', count));
}

/// A finite, non-negative float as `m × 2^e`, with what is needed to find the two points halfway
/// to its neighbours.
struct Binary {
    m: u64,
    e: i32,
    /// The float below is closer than the one above: a power of two above the smallest normal.
    lower_closer: bool,
}

impl Binary {
    fn new(fraction: u64, biased: i32, fraction_bits: u32, bias: i32) -> Self {
        if biased == 0 {
            return Self {
                m: fraction,
                e: 1 - bias,
                lower_closer: false,
            };
        }
        Self {
            m: fraction | 1 << fraction_bits,
            e: biased - bias,
            lower_closer: fraction == 0 && biased > 1,
        }
    }

    /// Whether the decimal `sci` (Rust's `{:e}` form) equals a point halfway to a neighbour,
    /// compared exactly in integers.
    fn is_midpoint(&self, sci: &str) -> bool {
        if self.m == 0 {
            return false;
        }
        let (digits, _, scale) = decimal(sci);
        let upper = (2 * self.m + 1, self.e - 1);
        let lower = if self.lower_closer {
            (4 * self.m - 1, self.e - 2)
        } else {
            (2 * self.m - 1, self.e - 1)
        };
        [upper, lower]
            .into_iter()
            .any(|(odd, twos)| decimal_equals(digits, scale, odd, twos))
    }

    /// When the value lies exactly halfway between `sci` and the decimal one unit away in the
    /// last digit, the one whose last digit is even, as Ryu picks; Rust may pick the odd one.
    fn half_even(&self, sci: Ascii) -> Ascii {
        let (digits, count, scale) = decimal(sci.as_str());
        if digits % 2 == 0 {
            return sci;
        }
        let twos = self.m.trailing_zeros() as i32;
        let odd = self.m >> twos;
        // value = digits ± ½ unit  ⇔  (2·digits ± 1) × 10^scale = m × 2^(e + 1)
        for (doubled, other) in [(2 * digits + 1, digits + 1), (2 * digits - 1, digits - 1)] {
            if decimal_equals(doubled, scale, odd, self.e + 1 + twos)
                && other.checked_ilog10() == Some(count - 1)
            {
                return Ascii::sci(other, count, scale);
            }
        }
        sci
    }
}

/// `1.234e5` as digits 1234, their count 4, and the power of ten of the last one, 2.
fn decimal(sci: &str) -> (u64, u32, i32) {
    let (mantissa, exponent) = split_sci(sci);
    let mut digits = 0u64;
    let mut count = 0;
    for byte in mantissa.bytes().filter(u8::is_ascii_digit) {
        digits = digits * 10 + u64::from(byte - b'0');
        count += 1;
    }
    (digits, count, exponent - (count as i32 - 1))
}

/// `digits × 10^scale == odd × 2^twos`, with `odd` odd and below 2^56.
fn decimal_equals(digits: u64, scale: i32, odd: u64, twos: i32) -> bool {
    if digits == 0 {
        return false;
    }
    let digit_twos = digits.trailing_zeros() as i32;
    let digits_odd = u128::from(digits >> digit_twos);
    let fives = scale.unsigned_abs();
    // 5^28 is above any `odd` or 17-digit `digits`, so a larger power cannot match.
    if fives > 27 {
        return false;
    }
    let power = 5u128.pow(fives);
    if scale >= 0 {
        digit_twos + scale == twos && digits_odd * power == u128::from(odd)
    } else {
        digit_twos == twos - scale && digits_odd == u128::from(odd) * power
    }
}

/// Room for the longest `{:e}` of an `f64`, `2.2250738585072014e-308`, on the stack.
#[derive(Default)]
struct Ascii {
    bytes: [u8; 32],
    len: usize,
}

impl Ascii {
    fn format(args: fmt::Arguments<'_>) -> Self {
        let mut ascii = Self::default();
        let _ = ascii.write_fmt(args);
        ascii
    }

    /// `digits` (with `count` digits) × 10^`scale` in Rust's `{:e}` form.
    fn sci(digits: u64, count: u32, scale: i32) -> Self {
        let mut ascii = Self::default();
        let text = digits.to_string();
        let (first, rest) = text.split_at(1);
        let point = if rest.is_empty() { "" } else { "." };
        let exponent = scale + count as i32 - 1;
        let _ = write!(ascii, "{first}{point}{rest}e{exponent}");
        ascii
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len]).unwrap_or("0e0")
    }
}

impl fmt::Write for Ascii {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len + s.len();
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// psql's `bytea` hex output: `\x` and two lowercase digits per byte.
fn push_bytes(out: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.reserve(2 + 2 * bytes.len());
    out.push_str("\\x");
    for byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0xf)]));
    }
}

/// PostgreSQL's array literal, `{1,NULL,"a b"}`, quoting elements as `array_out` does.
fn push_array(out: &mut String, items: &[Value]) {
    out.push('{');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match item {
            Value::Null => out.push_str("NULL"),
            Value::Array(inner) => push_array(out, inner),
            _ => {
                let start = out.len();
                push(item, out);
                if needs_array_quotes(&out[start..]) {
                    let element = out.split_off(start);
                    out.push('"');
                    for c in element.chars() {
                        if matches!(c, '"' | '\\') {
                            out.push('\\');
                        }
                        out.push(c);
                    }
                    out.push('"');
                }
            }
        }
    }
    out.push('}');
}

fn needs_array_quotes(element: &str) -> bool {
    element.is_empty()
        || element.eq_ignore_ascii_case("NULL")
        || element.bytes().any(|b| {
            matches!(
                b,
                b'{' | b'}' | b',' | b'"' | b'\\' | b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c
            )
        })
}

#[cfg(test)]
mod tests {
    use crate::OtherValue;

    use super::*;

    fn text(value: &Value) -> String {
        value_text(value, &mut String::new()).to_owned()
    }

    #[test]
    // Literals such as `320987.625` are exact in `f32`; their digits are what is being tested.
    #[allow(clippy::excessive_precision)]
    fn floats_print_as_postgresql_does() {
        // Pairs checked against PostgreSQL 18 (`select v::float8`, `select v::float4`).
        let doubles = [
            (1e15, "1e+15"),
            (1e14, "100000000000000"),
            (123456789012345.0, "123456789012345"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1.5e-7, "1.5e-07"),
            (1.0, "1"),
            (-2.5, "-2.5"),
            (1e300, "1e+300"),
            (f64::MAX, "1.7976931348623157e+308"),
            (5e-324, "5e-324"),
            (0.1, "0.1"),
            (100.0, "100"),
            (-0.0, "-0"),
            (0.0, "0"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
            // `6.93000693000693e+16` is shorter but sits exactly halfway to the next float.
            (69300069300069296.0, "6.9300069300069296e+16"),
        ];
        for (value, expected) in doubles {
            assert_eq!(text(&Value::Float64(value)), expected, "{value:e}");
        }
        let floats = [
            (123456.0, "123456"),
            (1234567.0, "1.234567e+06"),
            (1e6, "1e+06"),
            (1e5, "100000"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (0.1, "0.1"),
            (3.4e38, "3.4e+38"),
            (1e-45, "1e-45"),
            (16777217.0, "1.6777216e+07"),
            // Exactly halfway between `320987.62` and `320987.63`: the even one, as Ryu.
            (320987.625, "320987.62"),
        ];
        for (value, expected) in floats {
            assert_eq!(text(&Value::Float32(value)), expected, "{value:e}");
        }
    }

    #[test]
    fn scalars() {
        assert_eq!(text(&Value::Null), "NULL");
        assert_eq!(text(&Value::Bool(true)), "true");
        assert_eq!(text(&Value::Bool(false)), "false");
        assert_eq!(text(&Value::Int(i64::MIN)), "-9223372036854775808");
        assert_eq!(text(&Value::UInt(u64::MAX)), "18446744073709551615");
        assert_eq!(text(&Value::Bytes(vec![0x00, 0xff, 0x1a])), "\\x00ff1a");
        assert_eq!(text(&Value::Bytes(Vec::new())), "\\x");
        assert_eq!(text(&Value::Decimal("12.50".into())), "12.50");
        let other = Value::Other(Box::new(OtherValue {
            type_name: "interval".into(),
            text: "1 day".into(),
        }));
        assert_eq!(text(&other), "1 day");
    }

    #[test]
    fn arrays_print_as_postgresql_does() {
        let ints = Value::Array(vec![Value::Int(1), Value::Null, Value::Int(3)]);
        assert_eq!(text(&ints), "{1,NULL,3}");
        let texts = Value::Array(
            [
                "a b", "", "NULL", "null", "x\"y", "c,d", "b\\s", "{}", "plain",
            ]
            .into_iter()
            .map(|s| Value::Text(s.into()))
            .collect(),
        );
        assert_eq!(
            text(&texts),
            r#"{"a b","","NULL","null","x\"y","c,d","b\\s","{}",plain}"#
        );
        let grid = Value::Array(vec![
            Value::Array(vec![Value::Float64(1.5), Value::Float64(2.0)]),
            Value::Array(vec![Value::Float64(3.0), Value::Float64(4.0)]),
        ]);
        assert_eq!(text(&grid), "{{1.5,2},{3,4}}");
        let bytes = Value::Array(vec![Value::Bytes(vec![0x00, 0xff])]);
        assert_eq!(text(&bytes), r#"{"\\x00ff"}"#);
        assert_eq!(text(&Value::Array(Vec::new())), "{}");
    }

    #[test]
    fn borrowed_values_do_not_touch_scratch() {
        let mut scratch = String::from("kept");
        let value = Value::Text("x".into());
        assert_eq!(value_text(&value, &mut scratch), "x");
        assert_eq!(scratch, "kept");
    }
}
