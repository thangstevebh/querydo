//! How an answer is written: text of the database on one line each, names as SQL takes them, and
//! nothing longer than [`MAX_ANSWER_CHARS`].

use qd_core::DbKind;

/// The longest answer: Claude Code warns from 10,000 tokens on, and from 25,000 it keeps the answer
/// in a file instead of giving it to the agent.
pub const MAX_ANSWER_CHARS: usize = 20_000;

/// The longest text of the database in an answer.
const MAX_TEXT_CHARS: usize = 300;

/// Names further from the one asked for than this many are not suggested.
const NEAREST: usize = 3;

pub fn chars(text: &str) -> usize {
    text.chars().count()
}

/// Text of the database, so a comment cannot pass for a line of the answer.
pub fn one_line(text: &str) -> String {
    one_line_of(text, MAX_TEXT_CHARS)
}

/// [`one_line`], cut at `most` characters. Spaces inside a line stay: a name may have two.
pub fn one_line_of(text: &str, most: usize) -> String {
    let mut line = String::with_capacity(text.len().min(most * 4));
    let mut after_break = false;
    for c in text.trim().chars() {
        if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            line.truncate(line.trim_end().len());
            after_break = true;
        } else if !(after_break && c.is_whitespace()) {
            if after_break {
                line.push(' ');
                after_break = false;
            }
            line.push(c);
        }
    }
    cut(line, most)
}

fn cut(mut text: String, most: usize) -> String {
    if let Some((end, _)) = text.char_indices().nth(most) {
        let keep = text[..end]
            .char_indices()
            .next_back()
            .map_or(0, |(at, _)| at);
        text.truncate(keep);
        text.push('…');
    }
    text
}

/// A name as it must be written in SQL.
pub fn name(name: &str, kind: DbKind) -> String {
    one_line(&qd_sql::quote_identifier(name, kind))
}

pub fn full_name(namespace: &str, relation: &str, kind: DbKind) -> String {
    format!("{}.{}", name(namespace, kind), name(relation, kind))
}

pub fn names(all: &[String], kind: DbKind) -> String {
    let all: Vec<String> = all.iter().map(|one| name(one, kind)).collect();
    all.join(", ")
}

/// `1,250`
pub fn count(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A name of a connection in a command the user is told to run.
pub fn shell_word(word: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/');
    if word.chars().all(plain) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// The last word on the length: whole lines, up to [`MAX_ANSWER_CHARS`].
pub fn fitted(text: String) -> String {
    const CUT: &str = "\n(cut here: the answer was too long)";
    let Some((end, _)) = text.char_indices().nth(MAX_ANSWER_CHARS) else {
        return text;
    };
    let room = text[..end]
        .char_indices()
        .rev()
        .nth(CUT.len())
        .map_or(0, |(at, _)| at);
    let end = text[..room].rfind('\n').unwrap_or(room);
    format!("{}{CUT}", &text[..end])
}

/// The names most like `wanted`, best first.
pub fn nearest<'a, T>(
    wanted: &str,
    names: impl IntoIterator<Item = (&'a str, T)>,
) -> Vec<(&'a str, T)> {
    let wanted = wanted.to_lowercase();
    let length = chars(&wanted);
    if length == 0 || length > 128 {
        return Vec::new();
    }
    let mut scored: Vec<_> = names
        .into_iter()
        .filter_map(|(name, what)| {
            Some((distance(&wanted, length, &name.to_lowercase())?, name, what))
        })
        .collect();
    scored.sort_by(|a, b| (a.0, a.1.len(), a.1).cmp(&(b.0, b.1.len(), b.1)));
    scored.truncate(NEAREST);
    scored
        .into_iter()
        .map(|(_, name, what)| (name, what))
        .collect()
}

/// How far two names are, in edits; one inside the other is near. `None` when too far.
fn distance(wanted: &str, length: usize, name: &str) -> Option<usize> {
    if wanted == name {
        return Some(0);
    }
    let edits = edits(wanted, name);
    if edits <= (length / 3).max(1) {
        return Some(edits);
    }
    let inside =
        length >= 3 && (name.contains(wanted) || (name.len() >= 3 && wanted.contains(name)));
    inside.then_some(length)
}

fn edits(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let replace = corner + usize::from(x != *y);
            corner = row[j + 1];
            row[j + 1] = replace.min(row[j] + 1).min(corner + 1);
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_of_the_database_stays_on_its_line() {
        assert_eq!(one_line("one\n\n  two\r\nthree"), "one two three");
        assert_eq!(one_line("a \u{2028} b\u{85}c\u{7}d\te"), "a b c d e");
        assert_eq!(one_line("two  spaces"), "two  spaces");
        assert_eq!(one_line("\n lead and trail \n"), "lead and trail");
        assert_eq!(one_line(""), "");
        let long = "ẃ".repeat(301);
        let line = one_line(&long);
        assert_eq!(chars(&line), 300);
        assert!(line.ends_with('…'));
        assert_eq!(one_line(&"ẃ".repeat(300)), "ẃ".repeat(300));
    }

    #[test]
    fn names_are_written_as_sql_takes_them() {
        assert_eq!(name("orders", DbKind::Postgres), "orders");
        assert_eq!(name("order notes", DbKind::Postgres), "\"order notes\"");
        assert_eq!(name("order", DbKind::MySql), "`order`");
        assert_eq!(name("Order Details", DbKind::SqlServer), "[Order Details]");
        assert_eq!(name("a\nschema x:", DbKind::Postgres), "\"a schema x:\"");
    }

    #[test]
    fn numbers_and_shell_words() {
        assert_eq!(
            [0, 999, 1000, 1_234_567].map(count),
            ["0", "999", "1,000", "1,234,567"]
        );
        assert_eq!(shell_word("shop-1"), "shop-1");
        assert_eq!(shell_word("my shop's"), r"'my shop'\''s'");
    }

    #[test]
    fn an_answer_ends_at_a_line_within_the_limit() {
        let line = "říz káva\n";
        let short = line.repeat(10);
        assert_eq!(fitted(short.clone()), short);
        let long = fitted(line.repeat(5_000));
        assert!(chars(&long) <= MAX_ANSWER_CHARS, "{}", chars(&long));
        assert!(chars(&long) > MAX_ANSWER_CHARS - 100);
        assert!(long.contains("říz káva\n(cut here"));
        let no_breaks = fitted("x".repeat(30_000));
        assert!(chars(&no_breaks) <= MAX_ANSWER_CHARS);
    }

    #[test]
    fn the_nearest_names() {
        let all = [
            "orders",
            "order_items",
            "customers",
            "Orders_old",
            "payments",
        ];
        let near = |wanted: &str| -> Vec<&str> {
            nearest(wanted, all.map(|name| (name, ())))
                .into_iter()
                .map(|(name, ())| name)
                .collect()
        };
        assert_eq!(near("order"), ["orders", "Orders_old", "order_items"]);
        assert_eq!(near("custmers"), ["customers"]);
        assert_eq!(near("ORDERS")[0], "orders");
        assert_eq!(near("zzz"), [""; 0]);
        assert_eq!(near(""), [""; 0]);
        assert_eq!(near(&"x".repeat(5_000)), [""; 0]);
    }
}
