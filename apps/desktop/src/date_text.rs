//! What the date and time picker reads and writes, apart from the screen: the text typed into its
//! field, the text it writes back, the weeks of a month as the calendar lays them out, and the
//! moves of its keys. The text it writes is ISO, as `order::instant` reads it, so a filter compares
//! a value as the sort orders it.

use chrono::{Datelike, FixedOffset, Local, NaiveDate, NaiveTime, Timelike, Utc};
use rust_i18n::t;

/// The years the field takes and the calendar goes through.
pub const YEARS: std::ops::RangeInclusive<i32> = 1..=9999;

/// What a picker holds, from the type of its column.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// `YYYY-MM-DD`; the calendar has no time row.
    Date,
    /// `YYYY-MM-DD HH:MM:SS`.
    DateTime,
    /// `YYYY-MM-DD HH:MM:SS +07:00`. The offset is the one of the column's values: a text typed
    /// without one takes it. The time stays the time of the value, in its own offset.
    Zoned(FixedOffset),
}

impl Kind {
    pub fn has_time(self) -> bool {
        !matches!(self, Kind::Date)
    }

    pub fn offset(self) -> Option<FixedOffset> {
        match self {
            Kind::Zoned(offset) => Some(offset),
            _ => None,
        }
    }
}

/// A value of a picker: midnight for a date.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Moment {
    pub date: NaiveDate,
    pub time: NaiveTime,
    /// Only for [`Kind::Zoned`].
    pub offset: Option<FixedOffset>,
}

impl Moment {
    pub fn on(date: NaiveDate, kind: Kind) -> Self {
        Self {
            date,
            time: NaiveTime::MIN,
            offset: kind.offset(),
        }
    }

    /// The text the field shows for the value, which is also the text a screen compares.
    pub fn text(&self, kind: Kind) -> String {
        let date = self.date.format("%Y-%m-%d").to_string();
        if !kind.has_time() {
            return date;
        }
        let time = &self.time;
        let mut text = format!(
            "{date} {:02}:{:02}:{:02}",
            time.hour(),
            time.minute(),
            time.second()
        );
        let nanos = time.nanosecond();
        if nanos > 0 {
            let digits = format!("{nanos:09}");
            text.push('.');
            text.push_str(digits.trim_end_matches('0'));
        }
        if let Some(offset) = self.offset.or(kind.offset()) {
            text.push(' ');
            text.push_str(&offset_text(offset));
        }
        text
    }
}

/// `+07:00`, `-03:30`; the seconds only when there are some, as an old local mean time has.
pub fn offset_text(offset: FixedOffset) -> String {
    let seconds = offset.local_minus_utc();
    let sign = if seconds < 0 { '-' } else { '+' };
    let seconds = seconds.unsigned_abs();
    let mut text = format!("{sign}{:02}:{:02}", seconds / 3600, seconds / 60 % 60);
    if !seconds.is_multiple_of(60) {
        text.push_str(&format!(":{:02}", seconds % 60));
    }
    text
}

/// Why a text is not a value; the field says it under itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Problem {
    /// Not in the form of the kind.
    Form,
    Year,
    Month,
    /// Under 1 or over 31.
    Day,
    /// Past the last day of its month.
    DayOfMonth {
        year: i32,
        month: u32,
    },
    Hour,
    Minute,
    Second,
    Offset,
}

impl Problem {
    pub fn text(self, kind: Kind) -> String {
        match self {
            Problem::Form => match kind {
                Kind::Date => t!("date_picker.form_date"),
                Kind::DateTime => t!("date_picker.form_date_time"),
                Kind::Zoned(_) => t!("date_picker.form_zoned"),
            }
            .into(),
            Problem::Year => t!("date_picker.year").into(),
            Problem::Month => t!("date_picker.month").into(),
            Problem::Day => t!("date_picker.day").into(),
            Problem::DayOfMonth { year, month } => t!(
                "date_picker.day_of_month",
                month = month_name(month),
                year = year,
                days = days_in_month(year, month)
            )
            .into(),
            Problem::Hour => t!("date_picker.hour").into(),
            Problem::Minute => t!("date_picker.minute").into(),
            Problem::Second => t!("date_picker.second").into(),
            Problem::Offset => t!("date_picker.offset").into(),
        }
    }
}

/// Reads a typed text: `2026-12-04`, then for a kind with a time ` 14:30`, `T14:30:00`,
/// `14:30:00.123456`, and for a zoned one `Z`, `+07`, `+0700` or ` +07:00`. A date alone is
/// midnight. An empty text is no value.
pub fn read(text: &str, kind: Kind) -> Result<Option<Moment>, Problem> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let mut read = Reader::new(text);
    let year = read.digits(4, 4).ok_or(Problem::Form)?;
    read.expect(b'-')?;
    let month = read.digits(1, 2).ok_or(Problem::Form)?;
    read.expect(b'-')?;
    let day = read.digits(1, 2).ok_or(Problem::Form)?;
    let mut time = None;
    if kind.has_time() && (read.eat(b'T') || read.eat(b't') || read.spaces()) {
        let hour = read.digits(1, 2).ok_or(Problem::Form)?;
        read.expect(b':')?;
        let minute = read.digits(2, 2).ok_or(Problem::Form)?;
        let mut second = 0;
        let mut nanos = 0;
        if read.eat(b':') {
            second = read.digits(2, 2).ok_or(Problem::Form)?;
            if read.eat(b'.') {
                let digits = read.run_of_digits();
                if digits.is_empty() || digits.len() > 9 {
                    return Err(Problem::Form);
                }
                nanos = format!("{digits:0<9}").parse().map_err(|_| Problem::Form)?;
            }
        }
        time = Some((hour, minute, second, nanos));
    }
    let mut offset = None;
    if let Kind::Zoned(_) = kind {
        let at = read.at;
        read.spaces();
        if read.is_end() {
            read.at = at;
        } else {
            offset = Some(read.offset()?);
        }
    }
    // Left over: a time typed for a date, an offset for a time without one.
    if !read.is_end() {
        return Err(Problem::Form);
    }
    let year = year as i32;
    if !YEARS.contains(&year) {
        return Err(Problem::Year);
    }
    if !(1..=12).contains(&month) {
        return Err(Problem::Month);
    }
    if !(1..=31).contains(&day) {
        return Err(Problem::Day);
    }
    let date =
        NaiveDate::from_ymd_opt(year, month, day).ok_or(Problem::DayOfMonth { year, month })?;
    let time = match time {
        None => NaiveTime::MIN,
        Some((hour, minute, second, nanos)) => {
            if hour > 23 {
                return Err(Problem::Hour);
            }
            if minute > 59 {
                return Err(Problem::Minute);
            }
            if second > 59 {
                return Err(Problem::Second);
            }
            NaiveTime::from_hms_nano_opt(hour, minute, second, nanos).ok_or(Problem::Form)?
        }
    };
    Ok(Some(Moment {
        date,
        time,
        offset: offset.or(kind.offset()),
    }))
}

/// One part of the time row: an hour up to 23, a minute or a second up to 59.
pub fn part(text: &str, most: u32) -> Option<u32> {
    let text = text.trim();
    if text.is_empty() || text.len() > 2 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|value| *value <= most)
}

/// Now, as a value of `kind`: the time of the machine, or the time at the column's offset.
pub fn now(kind: Kind) -> Moment {
    let (date, time) = match kind.offset() {
        Some(offset) => {
            let now = Utc::now().with_timezone(&offset);
            (now.date_naive(), now.time())
        }
        None => {
            let now = Local::now();
            (now.date_naive(), now.time())
        }
    };
    Moment {
        date,
        time: whole_seconds(time),
        offset: kind.offset(),
    }
}

pub fn whole_seconds(time: NaiveTime) -> NaiveTime {
    time.with_nanosecond(0).unwrap_or(time)
}

/// The weeks the calendar shows for a month: Monday to Sunday, from the week of the 1st to the
/// week of the last day, so four to six of them.
pub fn weeks(year: i32, month: u32) -> Vec<[NaiveDate; 7]> {
    let Some(first) = NaiveDate::from_ymd_opt(year, month, 1) else {
        return Vec::new();
    };
    let last = first + chrono::Days::new(u64::from(days_in_month(year, month)) - 1);
    let mut start = first - chrono::Days::new(u64::from(first.weekday().num_days_from_monday()));
    let mut weeks = Vec::new();
    while start <= last {
        let week = std::array::from_fn(|day| start + chrono::Days::new(day as u64));
        weeks.push(week);
        start = start + chrono::Days::new(7);
    }
    weeks
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    match (
        NaiveDate::from_ymd_opt(year, month, 1),
        NaiveDate::from_ymd_opt(next_year, next_month, 1),
    ) {
        (Some(first), Some(next)) => (next - first).num_days() as u32,
        _ => 31,
    }
}

/// `date` moved by `days`, kept within [`YEARS`].
pub fn moved(date: NaiveDate, days: i64) -> NaiveDate {
    let moved = if days >= 0 {
        date.checked_add_days(chrono::Days::new(days as u64))
    } else {
        date.checked_sub_days(chrono::Days::new(days.unsigned_abs()))
    };
    match moved {
        Some(moved) if YEARS.contains(&moved.year()) => moved,
        _ if days < 0 => NaiveDate::from_ymd_opt(*YEARS.start(), 1, 1).unwrap_or(date),
        _ => NaiveDate::from_ymd_opt(*YEARS.end(), 12, 31).unwrap_or(date),
    }
}

/// The month `by` months from (`year`, `month`), kept within [`YEARS`].
pub fn month_moved(year: i32, month: u32, by: i32) -> (i32, u32) {
    let index = year * 12 + month as i32 - 1 + by;
    let lowest = YEARS.start() * 12;
    let highest = YEARS.end() * 12 + 11;
    let index = index.clamp(lowest, highest);
    (index.div_euclid(12), index.rem_euclid(12) as u32 + 1)
}

pub fn month_name(month: u32) -> String {
    match month {
        1 => t!("date_picker.months.january"),
        2 => t!("date_picker.months.february"),
        3 => t!("date_picker.months.march"),
        4 => t!("date_picker.months.april"),
        5 => t!("date_picker.months.may"),
        6 => t!("date_picker.months.june"),
        7 => t!("date_picker.months.july"),
        8 => t!("date_picker.months.august"),
        9 => t!("date_picker.months.september"),
        10 => t!("date_picker.months.october"),
        11 => t!("date_picker.months.november"),
        _ => t!("date_picker.months.december"),
    }
    .into()
}

/// The heads of the calendar's columns, Monday first.
pub fn weekday_heads() -> [String; 7] {
    [
        t!("date_picker.weekdays.mo"),
        t!("date_picker.weekdays.tu"),
        t!("date_picker.weekdays.we"),
        t!("date_picker.weekdays.th"),
        t!("date_picker.weekdays.fr"),
        t!("date_picker.weekdays.sa"),
        t!("date_picker.weekdays.su"),
    ]
    .map(Into::into)
}

/// `December 2026`, the head of the calendar.
pub fn month_head(year: i32, month: u32) -> String {
    t!(
        "date_picker.month_head",
        month = month_name(month),
        year = year
    )
    .into()
}

/// What a screen reader says for a day: `Friday, December 4, 2026`.
pub fn day_label(date: NaiveDate) -> String {
    let weekday = match date.weekday() {
        chrono::Weekday::Mon => t!("date_picker.days.monday"),
        chrono::Weekday::Tue => t!("date_picker.days.tuesday"),
        chrono::Weekday::Wed => t!("date_picker.days.wednesday"),
        chrono::Weekday::Thu => t!("date_picker.days.thursday"),
        chrono::Weekday::Fri => t!("date_picker.days.friday"),
        chrono::Weekday::Sat => t!("date_picker.days.saturday"),
        chrono::Weekday::Sun => t!("date_picker.days.sunday"),
    };
    t!(
        "date_picker.day_label",
        weekday = weekday,
        month = month_name(date.month()),
        day = date.day(),
        year = date.year()
    )
    .into()
}

struct Reader<'a> {
    text: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text: text.as_bytes(),
            at: 0,
        }
    }

    fn is_end(&self) -> bool {
        self.at == self.text.len()
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.text.get(self.at) == Some(&byte) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), Problem> {
        if self.eat(byte) {
            Ok(())
        } else {
            Err(Problem::Form)
        }
    }

    fn spaces(&mut self) -> bool {
        let start = self.at;
        while self.eat(b' ') {}
        self.at > start
    }

    fn run_of_digits(&mut self) -> &'a str {
        let start = self.at;
        while self.text.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        std::str::from_utf8(&self.text[start..self.at]).unwrap_or_default()
    }

    /// `fewest` to `most` digits, and no more.
    fn digits(&mut self, fewest: usize, most: usize) -> Option<u32> {
        let digits = self.run_of_digits();
        if digits.len() < fewest || digits.len() > most {
            return None;
        }
        digits.parse().ok()
    }

    /// `Z`, `+07`, `+0700`, `+07:00`; under 16 hours, as PostgreSQL takes.
    fn offset(&mut self) -> Result<FixedOffset, Problem> {
        if self.eat(b'Z') || self.eat(b'z') {
            return FixedOffset::east_opt(0).ok_or(Problem::Offset);
        }
        let sign = if self.eat(b'+') {
            1
        } else if self.eat(b'-') {
            -1
        } else {
            return Err(Problem::Form);
        };
        let digits = self.run_of_digits();
        let (hours, mut minutes) = match digits.len() {
            1 | 2 => (digits.parse::<i32>().map_err(|_| Problem::Offset)?, 0),
            4 => (
                digits[..2].parse().map_err(|_| Problem::Offset)?,
                digits[2..].parse().map_err(|_| Problem::Offset)?,
            ),
            _ => return Err(Problem::Offset),
        };
        if digits.len() <= 2 && self.eat(b':') {
            minutes = self.digits(2, 2).ok_or(Problem::Offset)? as i32;
        }
        if hours > 15 || minutes > 59 {
            return Err(Problem::Offset);
        }
        FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60)).ok_or(Problem::Offset)
    }
}

#[cfg(test)]
mod tests {
    use chrono::{FixedOffset, NaiveDate, NaiveTime};

    use super::{
        Kind, Moment, Problem, day_label, days_in_month, month_head, month_moved, moved, part,
        read, weeks,
    };
    use crate::order::{Time, instant};

    fn ict() -> FixedOffset {
        FixedOffset::east_opt(7 * 3600).unwrap()
    }

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn at(year: i32, month: u32, day: u32, h: u32, m: u32, s: u32) -> Moment {
        Moment {
            date: date(year, month, day),
            time: NaiveTime::from_hms_opt(h, m, s).unwrap(),
            offset: None,
        }
    }

    #[test]
    fn the_forms_people_type_read_as_one_value() {
        let want = Some(at(2026, 12, 4, 14, 30, 0));
        for text in [
            "2026-12-04 14:30:00",
            "2026-12-04 14:30",
            "2026-12-04T14:30:00",
            "2026-12-04t14:30",
            "  2026-12-4  14:30:00 ",
        ] {
            assert_eq!(read(text, Kind::DateTime), Ok(want), "{text}");
        }
        assert_eq!(
            read("2026-12-04 9:05", Kind::DateTime),
            Ok(Some(at(2026, 12, 4, 9, 5, 0)))
        );
        assert_eq!(
            read("2026-12-04", Kind::DateTime),
            Ok(Some(at(2026, 12, 4, 0, 0, 0))),
            "a date alone is midnight"
        );
        assert_eq!(read("", Kind::DateTime), Ok(None));
        assert_eq!(read("   ", Kind::Date), Ok(None));
    }

    #[test]
    fn a_fraction_of_a_second_is_kept() {
        let moment = read("2026-12-04 14:30:00.123450", Kind::DateTime)
            .unwrap()
            .unwrap();
        assert_eq!(
            moment.time.format("%H:%M:%S%.f").to_string(),
            "14:30:00.123450"
        );
        assert_eq!(moment.text(Kind::DateTime), "2026-12-04 14:30:00.12345");
        let nanos = read("2026-12-04 00:00:00.000000001", Kind::DateTime).unwrap();
        assert_eq!(
            nanos.unwrap().text(Kind::DateTime),
            "2026-12-04 00:00:00.000000001"
        );
        assert_eq!(
            read("2026-12-04 00:00:00.", Kind::DateTime),
            Err(Problem::Form)
        );
        assert_eq!(
            read("2026-12-04 00:00:00.1234567890", Kind::DateTime),
            Err(Problem::Form),
            "past nanoseconds"
        );
    }

    #[test]
    fn each_wrong_part_says_what_is_wrong() {
        let wrong = |text: &str| read(text, Kind::DateTime).unwrap_err();
        assert_eq!(wrong("2026-13-04"), Problem::Month);
        assert_eq!(wrong("2026-00-04"), Problem::Month);
        assert_eq!(wrong("2026-12-32"), Problem::Day);
        assert_eq!(wrong("2026-12-00"), Problem::Day);
        assert_eq!(
            wrong("2026-02-29"),
            Problem::DayOfMonth {
                year: 2026,
                month: 2
            }
        );
        assert_eq!(
            read("2028-02-29", Kind::Date),
            Ok(Some(Moment::on(date(2028, 2, 29), Kind::Date)))
        );
        assert_eq!(
            wrong("2026-11-31"),
            Problem::DayOfMonth {
                year: 2026,
                month: 11
            }
        );
        assert_eq!(wrong("0000-01-01"), Problem::Year);
        assert_eq!(wrong("2026-12-04 24:00"), Problem::Hour);
        assert_eq!(wrong("2026-12-04 23:60"), Problem::Minute);
        assert_eq!(wrong("2026-12-04 23:59:60"), Problem::Second);
        for text in [
            "04/12/2026",
            "26-12-04",
            "20261204",
            "2026-12",
            "2026-12-04 14",
            "2026-12-04 14:3",
            "2026-12-04 14:30 +07:00",
            "yesterday",
            "2026-12-04x",
        ] {
            assert_eq!(wrong(text), Problem::Form, "{text}");
        }
    }

    #[test]
    fn a_date_takes_no_time() {
        assert_eq!(
            read("2026-12-04", Kind::Date),
            Ok(Some(Moment::on(date(2026, 12, 4), Kind::Date)))
        );
        assert_eq!(read("2026-12-04 00:00", Kind::Date), Err(Problem::Form));
        assert_eq!(read("2026-12-04T10:00", Kind::Date), Err(Problem::Form));
    }

    #[test]
    fn a_zoned_value_takes_the_columns_offset_unless_typed() {
        let kind = Kind::Zoned(ict());
        let moment = read("2026-12-04 14:30", kind).unwrap().unwrap();
        assert_eq!(moment.offset, Some(ict()));
        assert_eq!(moment.text(kind), "2026-12-04 14:30:00 +07:00");
        for (text, seconds) in [
            ("2026-12-04 14:30:00Z", 0),
            ("2026-12-04 14:30:00 z", 0),
            ("2026-12-04 14:30:00+07", 7 * 3600),
            ("2026-12-04 14:30:00 +0700", 7 * 3600),
            ("2026-12-04 14:30:00 -03:30", -(3 * 3600 + 1800)),
            ("2026-12-04T14:30:00+05:45", 5 * 3600 + 45 * 60),
        ] {
            let moment = read(text, kind).unwrap().unwrap();
            assert_eq!(moment.offset.unwrap().local_minus_utc(), seconds, "{text}");
        }
        assert_eq!(
            read("2026-12-04 14:30:00 -03:30", kind)
                .unwrap()
                .unwrap()
                .text(kind),
            "2026-12-04 14:30:00 -03:30",
            "the typed offset stays"
        );
        assert_eq!(read("2026-12-04 14:30 +16", kind), Err(Problem::Offset));
        assert_eq!(read("2026-12-04 14:30 +07:60", kind), Err(Problem::Offset));
        assert_eq!(read("2026-12-04 14:30 +123", kind), Err(Problem::Offset));
        assert_eq!(read("2026-12-04 14:30 ICT", kind), Err(Problem::Form));
        assert_eq!(
            read("2026-12-04", kind).unwrap().unwrap().text(kind),
            "2026-12-04 00:00:00 +07:00"
        );
    }

    #[test]
    fn the_text_written_reads_back_as_the_sort_reads_it() {
        let kind = Kind::Zoned(ict());
        let moment = read("2026-12-04 14:30:00.5", kind).unwrap().unwrap();
        let text = moment.text(kind);
        assert_eq!(read(&text, kind), Ok(Some(moment)));
        let utc = read("2026-12-04 07:30:00.5Z", kind).unwrap().unwrap();
        assert_eq!(
            instant(&text),
            instant(&utc.text(kind)),
            "one instant in two offsets"
        );
        assert!(matches!(instant(&text), Some(Time::At(_, 500_000_000))));
        assert!(instant(&Moment::on(date(2026, 12, 4), Kind::Date).text(Kind::Date)).is_some());
    }

    #[test]
    fn a_month_is_whole_weeks_from_monday() {
        let december = weeks(2026, 12);
        assert_eq!(december.len(), 5);
        assert_eq!(december[0][0], date(2026, 11, 30), "Monday before the 1st");
        assert_eq!(december[4][6], date(2027, 1, 3));
        // February 2027 starts on a Monday and has 28 days: four weeks.
        let february = weeks(2027, 2);
        assert_eq!(february.len(), 4);
        assert_eq!(february[0][0], date(2027, 2, 1));
        // August 2026 starts on a Saturday and ends on a Monday: six weeks.
        let august = weeks(2026, 8);
        assert_eq!(august.len(), 6);
        assert_eq!(august[5][0], date(2026, 8, 31));
        assert_eq!(days_in_month(2028, 2), 29);
        assert_eq!(days_in_month(2100, 2), 28);
        assert_eq!(days_in_month(2000, 2), 29);
    }

    #[test]
    fn moves_stay_in_the_years_the_field_takes() {
        assert_eq!(moved(date(2026, 12, 31), 1), date(2027, 1, 1));
        assert_eq!(moved(date(2026, 3, 1), -7), date(2026, 2, 22));
        assert_eq!(moved(date(9999, 12, 30), 7), date(9999, 12, 31));
        assert_eq!(moved(date(1, 1, 3), -7), date(1, 1, 1));
        assert_eq!(month_moved(2026, 12, 1), (2027, 1));
        assert_eq!(month_moved(2026, 1, -1), (2025, 12));
        assert_eq!(month_moved(2026, 5, -17), (2024, 12));
        assert_eq!(month_moved(9999, 12, 1), (9999, 12));
        assert_eq!(month_moved(1, 1, -1), (1, 1));
    }

    #[test]
    fn a_part_of_the_time_row_is_a_number_in_its_range() {
        assert_eq!(part("9", 23), Some(9));
        assert_eq!(part("09", 23), Some(9));
        assert_eq!(part("23", 23), Some(23));
        assert_eq!(part("24", 23), None);
        assert_eq!(part("60", 59), None);
        assert_eq!(part("", 59), None);
        assert_eq!(part("1a", 59), None);
        assert_eq!(part("007", 59), None);
        assert_eq!(part("-1", 59), None);
    }

    #[test]
    fn the_words_say_what_is_wrong_with_a_date() {
        assert_eq!(
            Problem::Month.text(Kind::DateTime),
            "Not a date: the month is 1 to 12."
        );
        assert_eq!(
            Problem::DayOfMonth {
                year: 2026,
                month: 2
            }
            .text(Kind::Date),
            "Not a date: February 2026 has 28 days."
        );
        assert_eq!(
            Problem::Form.text(Kind::Date),
            "Not a date: write it as YYYY-MM-DD."
        );
        assert_eq!(
            Problem::Form.text(Kind::DateTime),
            "Not a date: write it as YYYY-MM-DD HH:MM:SS."
        );
        assert_eq!(
            Problem::Hour.text(Kind::DateTime),
            "Not a time: the hour is 0 to 23."
        );
        assert_eq!(
            Problem::Offset.text(Kind::Zoned(ict())),
            "Not an offset: write it as +07:00."
        );
        assert_eq!(month_head(2026, 12), "December 2026");
        assert_eq!(day_label(date(2026, 12, 4)), "Friday, December 4, 2026");
    }
}
