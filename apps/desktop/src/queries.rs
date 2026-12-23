//! Rules of the saved queries that need no GPUI: names, the times the tree shows, the file Save to
//! File… suggests.

use std::fs::File;
use std::io::Read as _;
use std::path::Path;
use std::time::SystemTime;

use chrono::{DateTime, Datelike as _, Local};
use qd_store::MAX_QUERY_NAME_CHARS;
use rust_i18n::t;

/// The name a rename keeps: no control characters, no space at either end, at most 128 characters.
/// `None` when nothing is left, which keeps the old name.
pub fn clean_name(typed: &str) -> Option<String> {
    let spaced: String = typed
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let cut: String = spaced.trim().chars().take(MAX_QUERY_NAME_CHARS).collect();
    let name = cut.trim_end();
    (!name.is_empty()).then(|| name.to_owned())
}

/// What the rename field takes: it stops at 128 characters.
pub fn fits(typed: &str) -> bool {
    typed.chars().count() <= MAX_QUERY_NAME_CHARS
}

/// The number of a name as a new tab writes it: `Query 3`.
pub fn number(name: &str) -> Option<usize> {
    let number: usize = name.rsplit(' ').next()?.parse().ok()?;
    (t!("tab.draft", number = number) == name).then_some(number)
}

/// `Query N` of a new tab: one more than any such name in the app, open or saved, so a name is not
/// taken twice while its query lives.
pub fn next_number<'a>(names: impl IntoIterator<Item = &'a str>) -> usize {
    names.into_iter().filter_map(number).max().unwrap_or(0) + 1
}

/// The time at the end of a query's row: `14:02` today, `Yesterday`, else `Dec 3`.
pub fn when(modified: SystemTime, now: DateTime<Local>) -> String {
    let at = DateTime::<Local>::from(modified);
    let (day, today) = (at.date_naive(), now.date_naive());
    if day == today {
        at.format("%H:%M").to_string()
    } else if today.pred_opt() == Some(day) {
        t!("tree.yesterday").into_owned()
    } else if day.year() == today.year() {
        at.format("%b %-d").to_string()
    } else {
        at.format("%b %-d, %Y").to_string()
    }
}

/// The whole time, for the tooltip and Delete Query…: `Dec 4, 16:20`; the year when it is not
/// this one.
pub fn full_time(modified: SystemTime, now: DateTime<Local>) -> String {
    let at = DateTime::<Local>::from(modified);
    if at.year() == now.year() {
        at.format("%b %-d, %H:%M").to_string()
    } else {
        at.format("%b %-d, %Y, %H:%M").to_string()
    }
}

/// The first line with something on it, for the tooltip of a query's row.
pub fn first_line(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    const MOST: usize = 120;
    Some(if line.chars().count() > MOST {
        let cut: String = line.chars().take(MOST).collect();
        format!("{}…", cut.trim_end())
    } else {
        line.to_owned()
    })
}

/// [`first_line`] of a query's file, reading at most its first 64 KB.
pub fn first_line_in(path: &Path) -> Option<String> {
    let mut start = Vec::new();
    File::open(path)
        .ok()?
        .take(64 * 1024)
        .read_to_end(&mut start)
        .ok()?;
    first_line(&String::from_utf8_lossy(&start))
}

/// The file Save to File… suggests: the name, with what macOS would not take in a file name.
pub fn file_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| if matches!(c, '/' | ':') { '-' } else { c })
        .collect();
    let safe = safe.trim_start_matches('.');
    if safe.trim().is_empty() {
        "query.sql".to_owned()
    } else {
        format!("{safe}.sql")
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::TimeZone as _;

    use super::*;

    fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
    }

    #[test]
    fn names_are_cleaned_and_kept_within_the_limit() {
        assert_eq!(
            clean_name("  Order 42 items "),
            Some("Order 42 items".into())
        );
        assert_eq!(clean_name("a\tb\nc"), Some("a b c".into()));
        assert_eq!(clean_name(" \u{7} "), None);
        assert_eq!(clean_name(""), None);
        // The 128th character is the space before `tail`.
        let long = format!("{} tail", "x".repeat(MAX_QUERY_NAME_CHARS - 1));
        let cut = clean_name(&long).unwrap();
        assert_eq!(
            cut,
            "x".repeat(MAX_QUERY_NAME_CHARS - 1),
            "no space left at the end"
        );
        let wide = "ẅ".repeat(MAX_QUERY_NAME_CHARS + 5);
        assert_eq!(
            clean_name(&wide).unwrap().chars().count(),
            MAX_QUERY_NAME_CHARS
        );
        assert!(qd_store::check_query_name(&clean_name(&wide).unwrap()).is_ok());
        assert!(fits("short") && fits(&"ẅ".repeat(MAX_QUERY_NAME_CHARS)));
        assert!(!fits(&wide));
    }

    #[test]
    fn the_next_tab_number_goes_past_every_name() {
        assert_eq!(number("Query 12"), Some(12));
        assert_eq!(number("orders.sql"), None);
        assert_eq!(number("My Query 2"), None);
        assert_eq!(number("Query 02"), None);
        assert_eq!(next_number([]), 1);
        assert_eq!(
            next_number(["Query 3", "Order 42 items", "Query 9", "Query x"]),
            10
        );
    }

    #[test]
    fn times_read_short() {
        let now = at(2026, 12, 7, 14, 30);
        let time = |date: DateTime<Local>| SystemTime::from(date);
        assert_eq!(when(time(at(2026, 12, 7, 14, 2)), now), "14:02");
        assert_eq!(when(time(at(2026, 12, 7, 0, 0)), now), "00:00");
        assert_eq!(when(time(at(2026, 12, 6, 23, 59)), now), "Yesterday");
        assert_eq!(when(time(at(2026, 12, 3, 9, 0)), now), "Dec 3");
        assert_eq!(when(time(at(2025, 12, 31, 9, 0)), now), "Dec 31, 2025");
        let new_year = at(2027, 1, 1, 8, 0);
        assert_eq!(when(time(at(2026, 12, 31, 22, 0)), new_year), "Yesterday");
        assert_eq!(
            full_time(time(at(2026, 12, 4, 16, 20)), now),
            "Dec 4, 16:20"
        );
        assert_eq!(
            full_time(time(at(2025, 3, 9, 7, 5)), now),
            "Mar 9, 2025, 07:05"
        );
        let later = SystemTime::from(now) + Duration::from_secs(60);
        assert_eq!(when(later, now), "14:31", "a clock set back still reads");
    }

    #[test]
    fn the_tooltip_takes_the_first_line_with_text() {
        assert_eq!(
            first_line("\n  \n  select *\nfrom t"),
            Some("select *".into())
        );
        assert_eq!(first_line(" \n\t"), None);
        let long = format!("select {}", "x".repeat(200));
        let line = first_line(&long).unwrap();
        assert!(line.ends_with('…') && line.chars().count() == 121, "{line}");
    }

    #[test]
    fn the_file_name_is_one_macos_takes() {
        assert_eq!(file_name("Order 42 items"), "Order 42 items.sql");
        assert_eq!(file_name("a/b: c"), "a-b- c.sql");
        assert_eq!(file_name(".hidden"), "hidden.sql");
        assert_eq!(file_name("..."), "query.sql");
    }
}
