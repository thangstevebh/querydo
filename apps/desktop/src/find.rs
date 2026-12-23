//! What the find bar looks for in the text of an editor: plain text, whole words or a regular
//! expression, with or without case, and the text a replace puts in. Every mode goes through the
//! `regex` crate.

use std::ops::Range;

use regex::{Regex, RegexBuilder};
use regex_syntax::ast::ErrorKind;
use rust_i18n::t;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Match Case.
    pub case: bool,
    /// Match Whole Word.
    pub word: bool,
    /// Use Regular Expression.
    pub regex: bool,
}

/// Why a regular expression is not valid, in words rather than the crate's message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
    GroupUnclosed,
    GroupUnopened,
    ClassUnclosed,
    ClassRange,
    NothingToRepeat,
    Count,
    EndsWithEscape,
    UnknownEscape,
    GroupName,
    Backreference,
    LookAround,
    TooLarge,
    Other,
}

impl Invalid {
    pub fn text(self) -> String {
        match self {
            Invalid::GroupUnclosed => t!("find.invalid.group_unclosed"),
            Invalid::GroupUnopened => t!("find.invalid.group_unopened"),
            Invalid::ClassUnclosed => t!("find.invalid.class_unclosed"),
            Invalid::ClassRange => t!("find.invalid.class_range"),
            Invalid::NothingToRepeat => t!("find.invalid.nothing_to_repeat"),
            Invalid::Count => t!("find.invalid.count"),
            Invalid::EndsWithEscape => t!("find.invalid.ends_with_escape"),
            Invalid::UnknownEscape => t!("find.invalid.unknown_escape"),
            Invalid::GroupName => t!("find.invalid.group_name"),
            Invalid::Backreference => t!("find.invalid.backreference"),
            Invalid::LookAround => t!("find.invalid.look_around"),
            Invalid::TooLarge => t!("find.invalid.too_large"),
            Invalid::Other => t!("find.invalid.other"),
        }
        .into_owned()
    }

    fn of(pattern: &str, error: &regex::Error) -> Self {
        if matches!(error, regex::Error::CompiledTooBig(_)) {
            return Invalid::TooLarge;
        }
        let Err(error) = regex_syntax::ast::parse::Parser::new().parse(pattern) else {
            return Invalid::Other;
        };
        match error.kind() {
            ErrorKind::GroupUnclosed => Invalid::GroupUnclosed,
            ErrorKind::GroupUnopened => Invalid::GroupUnopened,
            ErrorKind::ClassUnclosed => Invalid::ClassUnclosed,
            ErrorKind::ClassRangeInvalid => Invalid::ClassRange,
            ErrorKind::RepetitionMissing => Invalid::NothingToRepeat,
            ErrorKind::RepetitionCountInvalid
            | ErrorKind::RepetitionCountDecimalEmpty
            | ErrorKind::RepetitionCountUnclosed
            | ErrorKind::DecimalEmpty
            | ErrorKind::DecimalInvalid => Invalid::Count,
            ErrorKind::EscapeUnexpectedEof => Invalid::EndsWithEscape,
            ErrorKind::EscapeUnrecognized
            | ErrorKind::EscapeHexEmpty
            | ErrorKind::EscapeHexInvalid
            | ErrorKind::EscapeHexInvalidDigit
            | ErrorKind::ClassEscapeInvalid => Invalid::UnknownEscape,
            ErrorKind::GroupNameDuplicate { .. }
            | ErrorKind::GroupNameEmpty
            | ErrorKind::GroupNameInvalid
            | ErrorKind::GroupNameUnexpectedEof => Invalid::GroupName,
            ErrorKind::UnsupportedBackreference => Invalid::Backreference,
            ErrorKind::UnsupportedLookAround => Invalid::LookAround,
            _ => Invalid::Other,
        }
    }
}

/// A query ready to search with.
#[derive(Clone, Debug)]
pub struct Pattern {
    regex: Regex,
    /// `$1`, `${name}` and `$$` in the replacement mean groups only for a regular expression.
    expand: bool,
}

impl Pattern {
    /// `None` for an empty query: nothing to look for.
    pub fn new(query: &str, options: Options) -> Result<Option<Self>, Invalid> {
        if query.is_empty() {
            return Ok(None);
        }
        let source = match (options.regex, options.word) {
            (true, true) => format!(r"\b(?:{query})\b"),
            (true, false) => query.to_owned(),
            (false, word) => {
                let edge = |c: Option<char>| word && c.is_some_and(is_word_char);
                let mut source = String::new();
                if edge(query.chars().next()) {
                    source.push_str(r"\b");
                }
                source.push_str(&regex::escape(query));
                if edge(query.chars().next_back()) {
                    source.push_str(r"\b");
                }
                source
            }
        };
        RegexBuilder::new(&source)
            .case_insensitive(!options.case)
            .multi_line(true)
            .build()
            .map(|regex| {
                Some(Self {
                    regex,
                    expand: options.regex,
                })
            })
            .map_err(|error| Invalid::of(query, &error))
    }

    /// Every match inside `within`, in order. A match of no text, as `^` gives, is not one.
    pub fn matches(&self, text: &str, within: Range<usize>) -> Vec<Range<usize>> {
        let start = within.start;
        self.regex
            .find_iter(&text[within])
            .filter(|found| !found.is_empty())
            .map(|found| start + found.start()..start + found.end())
            .collect()
    }

    /// Whether `text` has a match: a cell of the results counts once, however many it holds.
    pub fn finds(&self, text: &str) -> bool {
        self.regex.find_iter(text).any(|found| !found.is_empty())
    }

    /// The text that replaces the match at `at`.
    pub fn replacement(&self, text: &str, at: Range<usize>, with: &str) -> String {
        if !self.expand {
            return with.to_owned();
        }
        let captures = self
            .regex
            .captures_at(text, at.start)
            .filter(|captures| captures.get(0).map(|found| found.range()) == Some(at.clone()))
            .or_else(|| self.regex.captures(&text[at.clone()]));
        match captures {
            Some(captures) => expand(&captures, with),
            None => with.to_owned(),
        }
    }

    /// Replace All as one edit: the part of `text` from the first match to the end of the last,
    /// and what goes there instead. `None` without matches.
    pub fn replace_all(
        &self,
        text: &str,
        matches: &[Range<usize>],
        with: &str,
    ) -> Option<(Range<usize>, String)> {
        let span = matches.first()?.start..matches.last()?.end;
        let mut out = String::with_capacity(span.len());
        let mut at = span.start;
        for found in matches {
            out.push_str(&text[at..found.start]);
            out.push_str(&self.replacement(text, found.clone(), with));
            at = found.end;
        }
        Some((span, out))
    }
}

/// `$1` takes only digits, so `$1_state` is the first group and `_state`, as in most editors;
/// the crate's own expansion would read a group named `1_state`. `${name}` and `${1}` name a
/// group, `$$` is a `$`, and any other `$` stays. A group that is not there gives nothing.
fn expand(captures: &regex::Captures, with: &str) -> String {
    let mut out = String::with_capacity(with.len());
    let mut rest = with;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix('$') {
            out.push('$');
            rest = after;
        } else if let Some(name) = rest
            .strip_prefix('{')
            .and_then(|inner| inner.split_once('}'))
            .map(|(name, _)| name)
        {
            let group = match name.parse::<usize>() {
                Ok(number) => captures.get(number),
                Err(_) => captures.name(name),
            };
            out.push_str(group.map_or("", |found| found.as_str()));
            rest = &rest[name.len() + 2..];
        } else {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count().min(2);
            let number = match digits {
                2 if rest[..2].parse::<usize>().unwrap() < captures.len() => 2,
                0 => 0,
                _ => 1,
            };
            if number == 0 {
                out.push('$');
            } else {
                let group = rest[..number].parse::<usize>().unwrap();
                out.push_str(captures.get(group).map_or("", |found| found.as_str()));
                rest = &rest[number..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    const SQL: &str =
        "select o.status, c.status as customer_status\nfrom orders o\nwhere o.Status = 'open';";

    fn found(query: &str, options: Options, text: &str) -> Vec<&'static str> {
        let text: &'static str = Box::leak(text.to_owned().into_boxed_str());
        Pattern::new(query, options)
            .unwrap()
            .map(|pattern| {
                pattern
                    .matches(text, 0..text.len())
                    .into_iter()
                    .map(|range| &text[range])
                    .collect()
            })
            .unwrap_or_default()
    }

    const PLAIN: Options = Options {
        case: false,
        word: false,
        regex: false,
    };

    #[test]
    fn plain_text_ignores_case_until_asked() {
        assert_eq!(found("status", PLAIN, SQL).len(), 4);
        let case = Options {
            case: true,
            ..PLAIN
        };
        assert_eq!(found("status", case, SQL).len(), 3);
        assert_eq!(found("Status", case, SQL), ["Status"]);
    }

    #[test]
    fn plain_text_is_not_a_pattern() {
        assert_eq!(found("a.b", PLAIN, "axb a.b"), ["a.b"]);
        assert_eq!(found("(x)", PLAIN, "f(x) + (y)"), ["(x)"]);
        assert_eq!(found("$1", PLAIN, "cost $1 or $10"), ["$1", "$1"]);
        assert_eq!(found(r"\d", PLAIN, r"7 \d"), [r"\d"]);
    }

    #[test]
    fn whole_words_stop_at_letters_digits_and_underscores() {
        let word = Options {
            word: true,
            ..PLAIN
        };
        assert_eq!(found("status", word, SQL).len(), 3, "not customer_status");
        assert_eq!(
            found("id", word, "id, o.id, order_id, ids, id2"),
            ["id", "id"]
        );
        // A query that starts or ends with a sign has no word to end there.
        assert_eq!(found("o.", word, "o.id, foo.id"), ["o."]);
        assert_eq!(found("'open'", word, "= 'open';"), ["'open'"]);
    }

    #[test]
    fn regular_expressions_and_whole_words() {
        let regex = Options {
            regex: true,
            ..PLAIN
        };
        assert_eq!(found(r"o\.\w+", regex, SQL), ["o.status", "o.Status"]);
        assert_eq!(found("status|open", regex, SQL).len(), 5);
        let both = Options {
            word: true,
            ..regex
        };
        assert_eq!(found("status|open", both, SQL).len(), 4);
        assert_eq!(found("a|ab", both, "ab a"), ["ab", "a"]);
        assert_eq!(found("^from", regex, SQL), ["from"], "a line starts a line");
    }

    #[test]
    fn a_match_of_nothing_is_not_counted() {
        let regex = Options {
            regex: true,
            ..PLAIN
        };
        assert!(found("^", regex, "a\nb").is_empty());
        assert!(found(r"\b", regex, "a b").is_empty());
        assert_eq!(found("a*", regex, "aaa b a"), ["aaa", "a"]);
    }

    #[test]
    fn a_cell_finds_once_and_not_by_nothing() {
        let pattern = |query: &str, options| Pattern::new(query, options).unwrap().unwrap();
        let regex = Options {
            regex: true,
            ..PLAIN
        };
        assert!(pattern("open", PLAIN).finds("reopened by support, open"));
        assert!(!pattern("open", PLAIN).finds("shipped"));
        assert!(
            !pattern("x*", regex).finds("open"),
            "only a match of nothing"
        );
        assert!(pattern("p|x*", regex).finds("open"));
    }

    #[test]
    fn unicode_letters_and_case() {
        assert_eq!(found("říz", PLAIN, "Říz káva, říz"), ["Říz", "říz"]);
        let word = Options {
            word: true,
            ..PLAIN
        };
        assert_eq!(found("káva", word, "kávaška káva"), ["káva"]);
        assert_eq!(found("ß", PLAIN, "Straße"), ["ß"]);
    }

    #[test]
    fn an_empty_query_looks_for_nothing() {
        assert!(Pattern::new("", PLAIN).unwrap().is_none());
    }

    #[test]
    fn matches_stay_inside_the_selection() {
        let pattern = Pattern::new("status", PLAIN).unwrap().unwrap();
        let line = SQL.find('\n').unwrap();
        let inside = pattern.matches(SQL, 9..line);
        let texts: Vec<_> = inside.iter().map(|range| &SQL[range.clone()]).collect();
        assert_eq!(texts, ["status", "status", "status"]);
        assert!(
            inside
                .iter()
                .all(|range| range.start >= 9 && range.end <= line)
        );
        assert!(pattern.matches(SQL, 0..0).is_empty());
    }

    #[test]
    fn invalid_patterns_say_what_is_wrong() {
        let regex = Options {
            regex: true,
            ..PLAIN
        };
        let invalid = |query| Pattern::new(query, regex).unwrap_err();
        assert_eq!(invalid("(order|item"), Invalid::GroupUnclosed);
        assert_eq!(invalid("order)"), Invalid::GroupUnopened);
        assert_eq!(invalid("[abc"), Invalid::ClassUnclosed);
        assert_eq!(invalid("[z-a]"), Invalid::ClassRange);
        assert_eq!(invalid("*a"), Invalid::NothingToRepeat);
        assert_eq!(invalid("a{2"), Invalid::Count);
        assert_eq!(invalid("a\\"), Invalid::EndsWithEscape);
        assert_eq!(invalid(r"\q"), Invalid::UnknownEscape);
        assert_eq!(invalid("(?P<1a>x)"), Invalid::GroupName);
        assert_eq!(invalid(r"(a)\1"), Invalid::Backreference);
        assert_eq!(invalid("a(?=b)"), Invalid::LookAround);
        assert_eq!(invalid(r"\p{Nope}"), Invalid::Other);
        assert_eq!(invalid(r"(?:\w{500}){500}"), Invalid::TooLarge);
        // With Match Whole Word on, the message is about what the user wrote.
        let both = Options {
            word: true,
            ..regex
        };
        assert_eq!(
            Pattern::new("(order|item", both).unwrap_err(),
            Invalid::GroupUnclosed
        );
        assert_eq!(
            Invalid::GroupUnclosed.text(),
            "The pattern is not valid: a group is not closed."
        );
        assert_eq!(
            Invalid::EndsWithEscape.text(),
            r"The pattern is not valid: it ends with a lone \."
        );
        // Plain text never fails, whatever it holds.
        assert!(Pattern::new("(order|item", PLAIN).is_ok());
    }

    #[test]
    fn groups_go_into_the_replacement_of_a_regular_expression() {
        let regex = Options {
            regex: true,
            ..PLAIN
        };
        let text = "customer_status, last_status";
        let pattern = Pattern::new(r"(\w+)_status", regex).unwrap().unwrap();
        let matches = pattern.matches(text, 0..text.len());
        let replaced = |with| pattern.replacement(text, matches[1].clone(), with);
        assert_eq!(
            replaced("$1_state"),
            "last_state",
            "a name with an underscore"
        );
        assert_eq!(replaced("${1}_state"), "last_state");
        assert_eq!(replaced("<$0>"), "<last_status>");
        assert_eq!(
            replaced("$2|$9|${7}|${nope}"),
            "|||",
            "groups that are not there"
        );
        assert_eq!(replaced("$12"), "last2", "one group: `$1`, then 2");
        assert_eq!(replaced("cost $ and $$ and $x"), "cost $ and $ and $x");
        assert_eq!(replaced("${1"), "${1", "not closed: as written");
        assert_eq!(replaced("end $"), "end $");
        let named = Pattern::new(r"(?<who>\w+)_status", regex).unwrap().unwrap();
        assert_eq!(
            named.replacement(text, matches[0].clone(), "${who}: $$5"),
            "customer: $5"
        );
        let many = Pattern::new(r"(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)(k)", regex)
            .unwrap()
            .unwrap();
        let letters = "abcdefghijk";
        assert_eq!(many.replacement(letters, 0..11, "$11-$10-$1"), "k-j-a");
        let plain = Pattern::new("_status", PLAIN).unwrap().unwrap();
        let at = plain.matches(text, 0..text.len())[0].clone();
        assert_eq!(plain.replacement(text, at, "${1}$$"), "${1}$$");
    }

    #[test]
    fn replace_all_is_one_edit_from_the_first_match_to_the_last() {
        let text = "a status, b status, c";
        let pattern = Pattern::new("status", PLAIN).unwrap().unwrap();
        let matches = pattern.matches(text, 0..text.len());
        let (span, out) = pattern.replace_all(text, &matches, "state").unwrap();
        assert_eq!(&text[span.clone()], "status, b status");
        assert_eq!(out, "state, b state");
        let mut after = text.to_owned();
        after.replace_range(span, &out);
        assert_eq!(after, "a state, b state, c");
        assert!(pattern.replace_all(text, &[], "x").is_none());

        let regex = Options {
            regex: true,
            ..PLAIN
        };
        let swap = Pattern::new(r"(\w) (\w+)", regex).unwrap().unwrap();
        let text = "x status y state";
        let matches = swap.matches(text, 0..text.len());
        let (span, out) = swap.replace_all(text, &matches, "$2 ${1}").unwrap();
        assert_eq!((span, out.as_str()), (0..16, "status x state y"));
    }
}
