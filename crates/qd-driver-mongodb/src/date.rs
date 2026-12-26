//! Dates as ISO 8601. BSON counts milliseconds from 1970 in UTC.

const DAY: i64 = 86_400_000;

/// In UTC, with milliseconds when there are any. The crate `bson` writes years over 9999 wrongly;
/// here they have a sign and at least six digits, as in JavaScript.
pub(crate) fn date_text(millis: i64) -> String {
    let (year, month, day) = civil(millis.div_euclid(DAY));
    let of_day = millis.rem_euclid(DAY);
    let (hour, minute) = (of_day / 3_600_000, of_day / 60_000 % 60);
    let (second, milli) = (of_day / 1000 % 60, of_day % 1000);
    let year = match year {
        0..=9999 => format!("{year:04}"),
        _ => format!("{year:+07}"),
    };
    let fraction = match milli {
        0 => String::new(),
        _ => format!(".{milli:03}"),
    };
    format!("{year}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}{fraction}Z")
}

/// Year, month and day of a day counted from 1970-01-01, in the calendar of today at all times:
/// the algorithm Howard Hinnant published as `civil_from_days`.
fn civil(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days.rem_euclid(146_097);
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    (year + era * 400 + i64::from(month <= 2), month, day)
}

/// The other way round, his `days_from_civil`.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReadDate {
    pub millis: i64,
    /// A time of day without `Z` or an offset, read as UTC.
    pub zone_unsaid: bool,
}

/// `2026-12-24`, or with a time after `T` or a space, down to the hour: `2026-12-24T01:02:03.004Z`,
/// `2026-12-24 01:02+07:00`. Digits past the milliseconds are dropped. A day that is in no calendar
/// is no date.
pub(crate) fn read_date(text: &str) -> Option<ReadDate> {
    let (date, time) = match text.find(['T', 't', ' ']) {
        Some(at) => (&text[..at], Some(&text[at + 1..])),
        None => (text, None),
    };
    let (sign, digits) = match date.strip_prefix(['+', '-']) {
        Some(digits) => (date.starts_with('-'), digits),
        None => (false, date),
    };
    let mut parts = digits.split('-');
    let year_digits = if digits.len() == date.len() { 4 } else { 6 };
    let year = number(parts.next()?, year_digits, 0..=999_999)?;
    let year = if sign { -year } else { year };
    let month = number(parts.next()?, 2, 1..=12)?;
    let day = number(parts.next()?, 2, 1..=31)?;
    let days = days(year, month, day);
    if parts.next().is_some() || civil(days) != (year, month, day) {
        return None;
    }
    let (time, offset) = match time {
        Some(time) => clock(time)?,
        None => (0, Some(0)),
    };
    Some(ReadDate {
        millis: days * DAY + time - offset.unwrap_or(0),
        zone_unsaid: offset.is_none(),
    })
}

/// Milliseconds of the day, and of the zone's offset.
fn clock(text: &str) -> Option<(i64, Option<i64>)> {
    let (clock, zone) = match text.find(['Z', 'z', '+', '-']) {
        Some(at) => text.split_at(at),
        None => (text, ""),
    };
    let (clock, fraction) = match clock.split_once('.') {
        Some((clock, fraction)) => (clock, Some(fraction)),
        None => (clock, None),
    };
    let mut parts = clock.split(':');
    let hour = number(parts.next()?, 2, 0..=23)?;
    let minute = parts.next().map(|part| number(part, 2, 0..=59));
    let second = parts.next().map(|part| number(part, 2, 0..=59));
    if parts.next().is_some() || (fraction.is_some() && second.is_none()) {
        return None;
    }
    let (minute, second) = (minute.unwrap_or(Some(0))?, second.unwrap_or(Some(0))?);
    let milli = match fraction {
        Some(digits) if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) => {
            return None;
        }
        Some(digits) => format!("{digits:0<3}")[..3].parse().ok()?,
        None => 0,
    };
    let offset = match zone {
        "" => None,
        "Z" | "z" => Some(0),
        zone => {
            let digits = zone[1..].replacen(':', "", 1);
            let (hours, minutes) = digits.split_at_checked(2)?;
            let hours = number(hours, 2, 0..=23)?;
            let minutes = match minutes {
                "" if !zone.ends_with(':') => 0,
                minutes => number(minutes, 2, 0..=59)?,
            };
            let offset = (hours * 60 + minutes) * 60_000;
            Some(if zone.starts_with('-') {
                -offset
            } else {
                offset
            })
        }
    };
    let time = ((hour * 60 + minute) * 60 + second) * 1000 + milli;
    Some((time, offset))
}

fn number(text: &str, digits: usize, range: std::ops::RangeInclusive<i64>) -> Option<i64> {
    if text.len() != digits || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|number| range.contains(number))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_of_every_year() {
        for (millis, text) in [
            (0, "1970-01-01T00:00:00Z"),
            (-1, "1969-12-31T23:59:59.999Z"),
            (951_782_400_000, "2000-02-29T00:00:00Z"),
            (-2_203_891_200_000, "1900-03-01T00:00:00Z"),
            (253_402_300_799_999, "9999-12-31T23:59:59.999Z"),
            (253_402_300_800_000, "+010000-01-01T00:00:00Z"),
            (-62_167_219_200_000, "0000-01-01T00:00:00Z"),
            (-62_167_219_200_001, "-000001-12-31T23:59:59.999Z"),
        ] {
            assert_eq!(date_text(millis), text, "{millis}");
            let read = read_date(text).unwrap();
            assert_eq!((read.millis, read.zone_unsaid), (millis, false), "{text}");
        }
        assert_eq!(date_text(i64::MAX), "+292278994-08-17T07:12:55.807Z");
        assert_eq!(date_text(i64::MIN), "-292275055-05-16T16:47:04.192Z");
    }

    #[test]
    fn each_day_of_400_years_reads_as_itself() {
        for day in -146_097..146_097 {
            let (year, month, of_month) = civil(day);
            assert_eq!(days(year, month, of_month), day);
        }
    }

    #[test]
    fn dates_are_read_down_to_the_hour_and_with_an_offset() {
        const DAY_24: i64 = 1_798_070_400_000;
        const TIME: i64 = DAY_24 + 3_723_000;
        for (text, millis, zone_unsaid) in [
            ("2026-12-24", DAY_24, false),
            ("2026-12-24T01", DAY_24 + 3_600_000, true),
            ("2026-12-24T01:02", TIME - 3000, true),
            ("2026-12-24T01:02:03", TIME, true),
            ("2026-12-24 01:02:03", TIME, true),
            ("2026-12-24t01:02:03z", TIME, false),
            ("2026-12-24T01:02:03.4Z", TIME + 400, false),
            ("2026-12-24T01:02:03.004567Z", TIME + 4, false),
            ("2026-12-24T01:02:03+07:00", TIME - 25_200_000, false),
            ("2026-12-24T01:02:03+0700", TIME - 25_200_000, false),
            ("2026-12-24T01:02:03-03", TIME + 10_800_000, false),
        ] {
            let read = read_date(text);
            let expected = ReadDate {
                millis,
                zone_unsaid,
            };
            assert_eq!(read, Some(expected), "{text}");
        }
    }

    #[test]
    fn what_is_in_no_calendar_is_no_date() {
        for text in [
            "",
            "2026",
            "2026-12",
            "2026-12-24T",
            "2026-02-29",
            "2026-02-30",
            "2026-13-01",
            "2026-00-10",
            "2026-1-1",
            "26-12-24",
            "+2026-12-24",
            "2026-12-24-1",
            "2026-12-24T24:00",
            "2026-12-24T01:60",
            "2026-12-24T01:02:60",
            "2026-12-24T01:02.5",
            "2026-12-24T01:02:03.",
            "2026-12-24T01:02:03.x",
            "2026-12-24T01:02:03+7",
            "2026-12-24T01:02:03+07:",
            "2026-12-24T01:02:03+07:0",
            "2026-12-24T01:02:03+é7",
            "2026-12-24T01:02:03Zx",
            "24/12/2026",
            "tomorrow",
            "２026-12-24",
        ] {
            assert_eq!(read_date(text), None, "{text}");
        }
    }
}
