use crate::Dialect;
use crate::edit::{is_plain_number, value_literal};

use super::kind::{Target, ValueKind, is_old_sqlserver_datetime};

/// Why a typed value does not fit its column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueProblem {
    Missing,
    /// Digits with a dot for decimals and an optional exponent: `1.5`, `-2`, `3e4`.
    NotNumber,
    /// `2026-01-02`.
    NotDate,
    /// `2026-01-02` or `2026-01-02 10:30[:00[.123456]]`; a time zone offset only for a column
    /// that keeps one.
    NotDateTime,
    /// `true` or `false`.
    NotBool,
}

/// Whether `text`, as typed, can be written as a value of `kind`.
pub fn check_value(text: &str, kind: ValueKind) -> Result<(), ValueProblem> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(ValueProblem::Missing);
    }
    match kind {
        ValueKind::Number if !is_plain_number(trimmed) => Err(ValueProblem::NotNumber),
        ValueKind::Bool if bool_value(trimmed).is_none() => Err(ValueProblem::NotBool),
        ValueKind::Date => match moment(trimmed) {
            Some(Moment { time: None, .. }) => Ok(()),
            _ => Err(ValueProblem::NotDate),
        },
        ValueKind::DateTime => match moment(trimmed) {
            Some(Moment { offset: None, .. }) => Ok(()),
            _ => Err(ValueProblem::NotDateTime),
        },
        ValueKind::Instant if moment(trimmed).is_none() => Err(ValueProblem::NotDateTime),
        _ => Ok(()),
    }
}

/// Whether the statement writes `text` bare rather than as quoted text: a number, a boolean, or
/// digits for a computed column, whose type only the server knows.
pub fn is_bare(text: &str, kind: ValueKind) -> bool {
    match kind {
        ValueKind::Number | ValueKind::Bool => true,
        ValueKind::Unknown => is_plain_number(text.trim()),
        _ => false,
    }
}

/// The literal of a value `check_value` accepted, for a column of `kind` whose server type is
/// `type_name` (empty when not a column).
pub(crate) fn literal(text: &str, kind: ValueKind, type_name: &str, target: &Target) -> String {
    let db = target.kind();
    let trimmed = text.trim();
    match kind {
        ValueKind::Number => trimmed.to_owned(),
        ValueKind::Bool => {
            let value = bool_value(trimmed).unwrap_or(false);
            match target.dialect {
                Dialect::Postgres => if value { "true" } else { "false" }.to_owned(),
                _ => if value { "1" } else { "0" }.to_owned(),
            }
        }
        ValueKind::Date | ValueKind::DateTime | ValueKind::Instant => match moment(trimmed) {
            // MySQL and MariaDB compare a `TIMESTAMP` with the text before the offset, as if it
            // were in the session's time zone.
            Some(moment)
                if matches!(target.dialect, Dialect::MySql | Dialect::MariaDb)
                    && moment.offset.is_some() =>
            {
                format!(
                    "convert_tz('{}', '{}', @@session.time_zone)",
                    moment.clock(false),
                    moment.utc_offset()
                )
            }
            Some(moment) if target.dialect == Dialect::Sqlite && kind == ValueKind::DateTime => {
                format!("'{}'", moment.sqlite())
            }
            Some(moment) => {
                let old =
                    target.dialect == Dialect::SqlServer && is_old_sqlserver_datetime(type_name);
                format!("'{}'", moment.write(old))
            }
            None => value_literal(text, db),
        },
        ValueKind::Unknown if is_bare(trimmed, kind) => trimmed.to_owned(),
        ValueKind::Text | ValueKind::Other | ValueKind::Unknown => value_literal(text, db),
    }
}

/// A text literal whatever the column: the pattern of `like`.
pub(crate) fn text_literal(text: &str, target: &Target) -> String {
    value_literal(text, target.kind())
}

fn bool_value(text: &str) -> Option<bool> {
    match text.to_ascii_lowercase().as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

struct Moment<'a> {
    date: &'a str,
    time: Option<Time<'a>>,
    offset: Option<&'a str>,
}

struct Time<'a> {
    hour_minute: &'a str,
    second: Option<&'a str>,
    fraction: Option<&'a str>,
}

impl Moment<'_> {
    /// With a space between date and time. For SQL Server's `datetime` and `smalldatetime`, in
    /// the two forms it reads the same in every language: `20260102`, `2026-01-02T10:30:00`.
    /// The offset as `±HH:MM`, the one form SQL Server reads. SQLite never gets here: it has
    /// no type that keeps one.
    fn write(&self, old_sqlserver: bool) -> String {
        let mut out = self.clock(old_sqlserver);
        if self.offset.is_some() {
            out.push_str(&self.utc_offset());
        }
        out
    }

    /// `+07:00` for `+07`, `+0700` or `+07:00`; `+00:00` for `Z`.
    fn utc_offset(&self) -> String {
        match self.offset {
            None | Some("Z" | "z") => "+00:00".to_owned(),
            Some(offset) => {
                let (sign, digits) = offset.split_at(1);
                let digits = digits.replace(':', "");
                let (hours, minutes) = digits.split_at(2);
                let minutes = if minutes.is_empty() { "00" } else { minutes };
                format!("{sign}{hours}:{minutes}")
            }
        }
    }

    /// SQLite compares dates as text: the form its `datetime()` writes, `YYYY-MM-DD HH:MM:SS`, with
    /// the fraction only when it is not all zeros.
    fn sqlite(&self) -> String {
        let Some(time) = &self.time else {
            return format!("{} 00:00:00", self.date);
        };
        let mut out = format!(
            "{} {}:{}",
            self.date,
            time.hour_minute,
            time.second.unwrap_or("00")
        );
        if let Some(fraction) = time.fraction.filter(|f| f.bytes().any(|b| b != b'0')) {
            out.push('.');
            out.push_str(fraction);
        }
        out
    }

    /// The date and time without the offset.
    fn clock(&self, old_sqlserver: bool) -> String {
        let mut out = String::new();
        match (&self.time, old_sqlserver) {
            (None, true) => out.push_str(&self.date.replace('-', "")),
            (None, false) => out.push_str(self.date),
            (Some(time), _) => {
                out.push_str(self.date);
                out.push(if old_sqlserver { 'T' } else { ' ' });
                out.push_str(time.hour_minute);
                match time.second {
                    Some(second) => {
                        out.push(':');
                        out.push_str(second);
                    }
                    None if old_sqlserver => out.push_str(":00"),
                    None => {}
                }
                if let Some(fraction) = time.fraction {
                    out.push('.');
                    out.push_str(fraction);
                }
            }
        }
        out
    }
}

/// `YYYY-MM-DD`, then optionally ` HH:MM[:SS[.f…]]` (or `T` for the space), then optionally a
/// time zone offset `Z`, `±HH`, `±HHMM` or `±HH:MM`.
fn moment(text: &str) -> Option<Moment<'_>> {
    let (date, rest) = text.split_at_checked(10)?;
    if !is_date(date) {
        return None;
    }
    if rest.is_empty() {
        return Some(Moment {
            date,
            time: None,
            offset: None,
        });
    }
    let rest = rest.strip_prefix([' ', 'T', 't'])?;
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == ':' || c == '.'))
        .unwrap_or(rest.len());
    let (clock, zone) = rest.split_at(end);
    let time = time(clock)?;
    let zone = zone.strip_prefix(' ').unwrap_or(zone);
    let offset = if zone.is_empty() {
        None
    } else {
        Some(offset(zone)?)
    };
    Some(Moment {
        date,
        time: Some(time),
        offset,
    })
}

fn is_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let (Some(year), Some(month), Some(day)) = (
        number(&text[0..4]),
        number(&text[5..7]),
        number(&text[8..10]),
    ) else {
        return false;
    };
    (1..=12).contains(&month) && day >= 1 && day <= days_in(year, month)
}

fn days_in(year: u32, month: u32) -> u32 {
    match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn time(text: &str) -> Option<Time<'_>> {
    let (clock, fraction) = match text.split_once('.') {
        Some((clock, fraction)) => (clock, Some(fraction)),
        None => (text, None),
    };
    let mut parts = clock.split(':');
    let hour = two_digits(parts.next()?)?;
    let minute = two_digits(parts.next()?)?;
    let second = match parts.next() {
        Some(second) => Some(two_digits(second)?),
        None => None,
    };
    if parts.next().is_some() || hour > 23 || minute > 59 || second.is_some_and(|s| s > 59) {
        return None;
    }
    if let Some(fraction) = fraction {
        let digits = fraction.len();
        if second.is_none() || !(1..=9).contains(&digits) || number(fraction).is_none() {
            return None;
        }
    }
    let seconds_end = if second.is_some() { 8 } else { 5 };
    Some(Time {
        hour_minute: &clock[..5],
        second: second.map(|_| &clock[6..seconds_end]),
        fraction,
    })
}

fn offset(text: &str) -> Option<&str> {
    if text == "Z" || text == "z" {
        return Some(text);
    }
    let digits = text.strip_prefix(['+', '-'])?;
    let (hours, minutes) = match digits.len() {
        2 => (digits, "00"),
        4 => digits.split_at(2),
        5 if digits.as_bytes()[2] == b':' => (&digits[..2], &digits[3..]),
        _ => return None,
    };
    let (hours, minutes) = (two_digits(hours)?, two_digits(minutes)?);
    (hours <= 14 && minutes <= 59).then_some(text)
}

fn two_digits(text: &str) -> Option<u32> {
    if text.len() == 2 { number(text) } else { None }
}

fn number(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}
