//! What the FILTER field of a collection suggests at its caret: the words of Qdrant that go in the
//! object the caret is in, or the payload keys. The text is read as far as it goes, as it is seldom
//! whole JSON while it is typed.

use std::ops::Range;

/// What goes at the caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// A name of an object: these words of Qdrant still fit in it.
    Words(Vec<&'static str>),
    /// The text of `"key": `, a payload key.
    Key,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct At {
    pub place: Place,
    /// The word at the caret, without its quotes.
    pub word: Range<usize>,
    /// What a chosen word replaces, quotes included.
    pub whole: Range<usize>,
    /// The caret is in a string: the menu opens as it is typed.
    pub quoted: bool,
    /// A colon follows: the word has its value already.
    pub colon: bool,
}

/// What an object, or the items of a list, may hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Group,
    Condition,
    Match,
    Range,
    /// `is_empty` and `is_null` hold a key alone.
    KeyAlone,
    Other,
}

const GROUP: [&str; 3] = ["must", "should", "must_not"];
const MATCH: [&str; 4] = ["value", "any", "except", "text"];
const RANGE: [&str; 4] = ["gt", "gte", "lt", "lte"];
/// One of these goes with a key; the server reads one and says nothing of a second.
const COMPARES: [&str; 6] = [
    "match",
    "range",
    "geo_bounding_box",
    "geo_radius",
    "geo_polygon",
    "values_count",
];
/// Conditions of their own, with nothing beside them.
const ALONE: [&str; 5] = ["is_empty", "is_null", "has_id", "has_vector", "nested"];

/// What a chosen word brings with it: the text after its closing quote, how far from the end of
/// that text the caret goes, and whether the keys are suggested there at once.
pub struct Shape {
    pub text: &'static str,
    pub back: usize,
    pub keys: bool,
}

pub fn shape(word: &str) -> Shape {
    let (text, back, keys) = match word {
        "must" | "should" | "must_not" | "any" | "except" | "has_id" => (": []", 1, false),
        "match" | "range" => (": {}", 1, false),
        "is_empty" | "is_null" => (": {\"key\": \"\"}", 2, true),
        "key" => (": \"\"", 1, true),
        "text" => (": \"\"", 1, false),
        _ => (": ", 0, false),
    };
    Shape { text, back, keys }
}

/// What goes at `cursor`; `None` where nothing is suggested.
pub fn at(text: &str, cursor: usize) -> Option<At> {
    let mut cursor = cursor.min(text.len());
    while !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let tokens = tokens(text, cursor);
    let mut frames: Vec<Frame> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut found: Option<Caret> = None;
    for (ix, token) in tokens.iter().enumerate() {
        let here = found.is_none() && token.reaches(cursor);
        let on = here && token.holds(cursor);
        if here {
            let next = if on { tokens.get(ix + 1) } else { Some(token) };
            found = Some(caret(&frames, &open, on.then_some(token), next, cursor)?);
        }
        read(text, token, on, &mut frames, &mut open);
    }
    let found = match found {
        Some(found) => found,
        None => caret(&frames, &open, None, None, cursor)?,
    };
    let place = match found.name {
        true => Place::Words(words(&frames[found.frame])),
        false => Place::Key,
    };
    Some(At {
        place,
        word: found.word,
        whole: found.whole,
        quoted: found.quoted,
        colon: found.colon,
    })
}

/// The words that still fit beside the names an object has.
fn words(frame: &Frame) -> Vec<&'static str> {
    let has = |word: &str| frame.names.iter().any(|name| name == word);
    let missing = |list: &[&'static str]| -> Vec<&'static str> {
        list.iter().copied().filter(|word| !has(word)).collect()
    };
    match frame.scope {
        Scope::Group => missing(&GROUP),
        Scope::Condition => {
            if ALONE.iter().any(|word| has(word)) {
                return Vec::new();
            }
            if GROUP.iter().any(|word| has(word)) || has("min_should") {
                return missing(&GROUP);
            }
            let compares = COMPARES.iter().any(|word| has(word));
            let mut words = missing(&["key"]);
            if !compares {
                words.extend(["match", "range"]);
            }
            if words.len() == 3 {
                words.extend(["is_empty", "is_null", "has_id"]);
                words.extend(GROUP);
            }
            words
        }
        Scope::Match if MATCH.iter().any(|word| has(word)) => Vec::new(),
        Scope::Match => MATCH.to_vec(),
        Scope::Range => missing(&RANGE),
        Scope::KeyAlone => missing(&["key"]),
        Scope::Other => Vec::new(),
    }
}

struct Caret {
    frame: usize,
    /// Where a name goes, else the text of a key.
    name: bool,
    word: Range<usize>,
    whole: Range<usize>,
    quoted: bool,
    colon: bool,
}

/// `on` is the token the caret is in, `next` the one after the caret.
fn caret(
    frames: &[Frame],
    open: &[usize],
    on: Option<&Token>,
    next: Option<&Token>,
    cursor: usize,
) -> Option<Caret> {
    let frame = *open.last()?;
    let object = frames.get(frame).filter(|frame| frame.object)?;
    let next = next.map(|token| token.kind);
    let quoted = matches!(on.map(|token| token.kind), Some(Kind::Text { .. }));
    let name = match object.wants {
        Wants::Name => true,
        Wants::Value => false,
        // A name typed before the comma that should come first.
        Wants::Colon | Wants::Comma if quoted => true,
        Wants::Colon | Wants::Comma => return None,
    };
    if !name {
        let of_a_key = object.name.as_deref() == Some("key")
            && matches!(object.scope, Scope::Condition | Scope::KeyAlone);
        let has_value = on.is_none() && !matches!(next, None | Some(Kind::Comma | Kind::Close(_)));
        if !of_a_key || has_value {
            return None;
        }
    }
    let whole = on.map_or(cursor..cursor, |token| token.range.clone());
    let word = match on.map(|token| token.kind) {
        Some(Kind::Text { closed }) => whole.start + 1..whole.end - usize::from(closed),
        _ => whole.clone(),
    };
    Some(Caret {
        frame,
        name,
        word,
        whole,
        quoted,
        colon: matches!(next, Some(Kind::Colon)),
    })
}

struct Frame {
    object: bool,
    scope: Scope,
    wants: Wants,
    /// The name whose value comes next.
    name: Option<String>,
    /// The names of the object, without the one at the caret.
    names: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wants {
    Name,
    Colon,
    Value,
    Comma,
}

/// Takes `token` into the objects and lists open so far.
fn read(text: &str, token: &Token, at_caret: bool, frames: &mut Vec<Frame>, open: &mut Vec<usize>) {
    match token.kind {
        Kind::Open(object) => {
            let scope = inner_scope(open.last().map(|ix| &frames[*ix]), object);
            if let Some(ix) = open.last() {
                frames[*ix].wants = Wants::Comma;
            }
            open.push(frames.len());
            frames.push(Frame {
                object,
                scope,
                wants: if object { Wants::Name } else { Wants::Value },
                name: None,
                names: Vec::new(),
            });
        }
        Kind::Close(object) => {
            if let Some(at) = open.iter().rposition(|ix| frames[*ix].object == object) {
                open.truncate(at);
            }
        }
        _ => {
            let Some(frame) = open.last().map(|ix| &mut frames[*ix]) else {
                return;
            };
            if !frame.object {
                return;
            }
            match (token.kind, frame.wants) {
                (Kind::Comma, _) => {
                    frame.wants = Wants::Name;
                    frame.name = None;
                }
                (Kind::Colon, Wants::Colon) => frame.wants = Wants::Value,
                (Kind::Text { .. } | Kind::Bare, Wants::Value) => frame.wants = Wants::Comma,
                (Kind::Text { .. }, _) => {
                    let name = decoded(&text[token.range.clone()]);
                    if !at_caret {
                        frame.names.push(name.clone());
                    }
                    frame.name = Some(name);
                    frame.wants = Wants::Colon;
                }
                _ => {}
            }
        }
    }
}

/// What an object or a list opened in `outer` may hold.
fn inner_scope(outer: Option<&Frame>, object: bool) -> Scope {
    let Some(outer) = outer else {
        return if object { Scope::Group } else { Scope::Other };
    };
    if !outer.object {
        return if object { outer.scope } else { Scope::Other };
    }
    let Some(name) = outer.name.as_deref() else {
        return Scope::Other;
    };
    match (outer.scope, name) {
        (Scope::Group | Scope::Condition, name) if GROUP.contains(&name) => Scope::Condition,
        (Scope::Condition, "match") if object => Scope::Match,
        (Scope::Condition, "range") if object => Scope::Range,
        (Scope::Condition, "is_empty" | "is_null") if object => Scope::KeyAlone,
        _ => Scope::Other,
    }
}

fn decoded(string: &str) -> String {
    serde_json::from_str(string).unwrap_or_else(|_| string.trim_matches('"').to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// `{`, or `[`.
    Open(bool),
    Close(bool),
    Colon,
    Comma,
    Text {
        closed: bool,
    },
    /// A number, `true`, or a word typed without quotes.
    Bare,
}

struct Token {
    kind: Kind,
    range: Range<usize>,
}

impl Token {
    fn reaches(&self, cursor: usize) -> bool {
        match self.kind {
            Kind::Bare | Kind::Text { closed: false } => self.range.end >= cursor,
            _ => self.range.end > cursor,
        }
    }

    fn holds(&self, cursor: usize) -> bool {
        match self.kind {
            Kind::Text { .. } => self.range.start < cursor,
            Kind::Bare => self.range.start <= cursor,
            _ => false,
        }
    }
}

fn tokens(text: &str, cursor: usize) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let start = at;
        at += c.len_utf8();
        let kind = match c {
            '{' | '[' => Kind::Open(c == '{'),
            '}' | ']' => Kind::Close(c == '}'),
            ':' => Kind::Colon,
            ',' => Kind::Comma,
            '"' => {
                let closed;
                (at, closed) = string_end(text, start, cursor);
                Kind::Text { closed }
            }
            c if c.is_whitespace() => continue,
            _ => {
                let rest = &text[start..];
                at = start
                    + rest
                        .find(|c: char| {
                            c.is_whitespace()
                                || matches!(c, '{' | '}' | '[' | ']' | ':' | ',' | '"')
                        })
                        .unwrap_or(rest.len());
                Kind::Bare
            }
        };
        tokens.push(Token {
            kind,
            range: start..at,
        });
    }
    tokens
}

/// Where the string that starts at `start` ends, its closing quote included, and whether it has
/// one. While a string is typed, the next quote may open another one: `{"mat, "key": 1}`.
fn string_end(text: &str, start: usize, cursor: usize) -> (usize, bool) {
    let quote = quote_after(text, start + 1);
    if start >= cursor || quote.is_ok_and(|quote| quote < cursor) {
        return match quote {
            Ok(quote) => (quote + 1, true),
            Err(end) => (end, false),
        };
    }
    if text[start..cursor].contains('\n') {
        return (quote.unwrap_or_else(|end| end), false);
    }
    if let Ok(quote) = quote {
        let between = &text[cursor..quote];
        let next = text[quote + 1..].chars().next();
        if !between.contains([':', ',', '{', '}', '[', ']'])
            && !next.is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            return (quote + 1, true);
        }
    }
    let rest = &text[cursor..];
    let word = rest
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    (cursor + word, false)
}

/// The next quote from `from` that is not escaped, else where the line ends: JSON has no line
/// break in a string.
fn quote_after(text: &str, from: usize) -> Result<usize, usize> {
    let mut escaped = false;
    for (offset, c) in text[from..].char_indices() {
        match c {
            '\n' => return Err(from + offset),
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return Ok(from + offset),
            _ => {}
        }
    }
    Err(text.len())
}

#[cfg(test)]
mod tests {
    use super::{Place, at};

    /// The place at `|`.
    fn place(marked: &str) -> Option<super::At> {
        let cursor = marked.find('|').expect("a caret");
        at(&marked.replacen('|', "", 1), cursor)
    }

    fn words(marked: &str) -> Vec<&'static str> {
        match place(marked).map(|at| at.place) {
            Some(Place::Words(words)) => words,
            other => panic!("{marked}: {other:?}"),
        }
    }

    fn is_key(marked: &str) -> bool {
        place(marked).is_some_and(|at| at.place == Place::Key)
    }

    const CONDITION: [&str; 9] = [
        "key", "match", "range", "is_empty", "is_null", "has_id", "must", "should", "must_not",
    ];

    #[test]
    fn each_object_takes_its_own_words() {
        assert_eq!(words(r#"{"|"}"#), ["must", "should", "must_not"]);
        assert_eq!(words(r#"{"must": [{"|"}]}"#), CONDITION);
        assert_eq!(words(r#"{"must": {"|"}}"#), CONDITION);
        assert_eq!(
            words(r#"{"must": [{"should": [{"must_not": [{"|"}]}]}]}"#),
            CONDITION
        );
        assert_eq!(
            words(r#"{"must": [{"key": "a", "match": {"|"}}]}"#),
            ["value", "any", "except", "text"]
        );
        assert_eq!(
            words(r#"{"must": [{"key": "a", "range": {"|"}}]}"#),
            ["gt", "gte", "lt", "lte"]
        );
        assert_eq!(words(r#"{"must": [{"is_empty": {"|"}}]}"#), ["key"]);
        assert_eq!(words(r#"{"must_not": [{"is_null": {"|"}}]}"#), ["key"]);
    }

    #[test]
    fn a_word_that_no_longer_fits_is_not_offered() {
        assert_eq!(words(r#"{"must": [], "|"}"#), ["should", "must_not"]);
        assert_eq!(words(r#"{"|", "must_not": []}"#), ["must", "should"]);
        assert_eq!(
            words(r#"{"must": [{"key": "a", "|"}]}"#),
            ["match", "range"]
        );
        assert_eq!(
            words(r#"{"must": [{"|": 1, "match": {"value": 1}}]}"#),
            ["key"]
        );
        assert_eq!(
            words(r#"{"must": [{"key": "a", "match": {"value": 1}, "|"}]}"#),
            [""; 0]
        );
        assert_eq!(
            words(r#"{"must": [{"key": "a", "geo_radius": {}, "|"}]}"#),
            [""; 0]
        );
        assert_eq!(words(r#"{"must": [{"has_id": [1], "|"}]}"#), [""; 0]);
        assert_eq!(
            words(r#"{"must": [{"should": [], "|"}]}"#),
            ["must", "must_not"]
        );
        assert_eq!(
            words(r#"{"must": [{"key": "a", "range": {"gte": 1, "|"}}]}"#),
            ["gt", "lt", "lte"]
        );
        assert_eq!(
            words(r#"{"must": [{"key": "a", "match": {"any": [1], "|"}}]}"#),
            [""; 0]
        );
        assert_eq!(
            words(r#"{"must": [{"key": "a"}, {"|"}]}"#),
            CONDITION,
            "another object's names do not count"
        );
        assert_eq!(
            words(r#"{"must": [{"kye": "a", "|"}]}"#),
            CONDITION,
            "nor does a name Qdrant has not"
        );
    }

    #[test]
    fn a_name_being_changed_is_not_one_the_object_has() {
        assert_eq!(
            words(r#"{"must": [{"key": "a", "mat|ch": {"value": 1}}]}"#),
            ["match", "range"]
        );
        assert_eq!(words(r#"{"mu|st": []}"#), ["must", "should", "must_not"]);
    }

    #[test]
    fn the_text_of_a_key_takes_the_keys() {
        assert!(is_key(r#"{"must": [{"key": "|"}]}"#));
        assert!(is_key(r#"{"must": [{"key": "cou|ntry", "match": {}}]}"#));
        assert!(is_key(r#"{"must": [{"key": "día h|"}]}"#));
        assert!(is_key(r#"{"must": [{"is_empty": {"key": "|"}}]}"#));
        assert!(is_key(r#"{"must": [{"key": |}]}"#), "for Cmd+I");
        for text in [
            r#"{"must": [{"key": "a", "match": {"value": "|"}}]}"#,
            r#"{"must": [{"key": "a", "match": {"any": ["|"]}}]}"#,
            r#"{"must": [{"has_id": ["|"]}]}"#,
            r#"{"key": "|"}"#,
            r#"{"must": [{"nested": {"key": "|"}}]}"#,
            r#"{"must": [{"key": | "a"}]}"#,
            r#"{"must": "|"}"#,
        ] {
            assert_eq!(place(text), None, "{text}");
        }
    }

    #[test]
    fn nothing_where_neither_goes() {
        for text in [
            "|",
            "abc|",
            r#""|""#,
            r#"["|"]"#,
            r#"[{"a": "|"}]"#,
            "|{}",
            "{}|",
            r#"{"must"|}"#,
            r#"{"must"| : []}"#,
            r#"{"must": |}"#,
            r#"{"must": [|]}"#,
            r#"{"must": ["|"]}"#,
            r#"{"must": []|}"#,
            r#"{"must": [{"key": "a"|}]}"#,
            r#"{"must": [{"has_id": [1, 2|]}]}"#,
            "{\"must\": [{\"key\": \"a\n|\"}]}",
        ] {
            assert_eq!(place(text), None, "{text}");
        }
        for text in [
            r#"[{"|"}]"#,
            r#"{"min_should": {"|"}}"#,
            r#"{"must": [{"nested": {"|"}}]}"#,
            r#"{"must": [{"key": "a", "geo_radius": {"|"}}]}"#,
            r#"{"other": [{"|"}]}"#,
        ] {
            assert_eq!(words(text), [""; 0], "{text}");
        }
    }

    #[test]
    fn a_name_without_quotes_is_for_cmd_i() {
        let found = place("{|}").unwrap();
        assert!(!found.quoted);
        assert_eq!((found.word, found.whole), (1..1, 1..1));
        let found = place("{mu|}").unwrap();
        assert!(!found.quoted);
        assert_eq!((found.word, found.whole), (1..3, 1..3));
        let found = place(r#"{"must": [], |}"#).unwrap();
        assert_eq!(found.place, Place::Words(vec!["should", "must_not"]));
    }

    #[test]
    fn a_chosen_word_replaces_the_quotes_too() {
        let ranges = |marked: &str| {
            let at = place(marked).unwrap_or_else(|| panic!("{marked}"));
            let text = marked.replacen('|', "", 1);
            (
                text[at.word.clone()].to_owned(),
                text[at.whole.clone()].to_owned(),
                at.colon,
            )
        };
        let is = |word: &str, whole: &str, colon| (word.to_owned(), whole.to_owned(), colon);
        assert_eq!(ranges(r#"{"mu|"}"#), is("mu", r#""mu""#, false));
        assert_eq!(ranges(r#"{"m|ust" : []}"#), is("must", r#""must""#, true));
        assert_eq!(ranges(r#"{"|": []}"#), is("", r#""""#, true));
        assert_eq!(
            ranges(r#"{"must": [{"key": "día h|ábil"}]}"#),
            is("día hábil", r#""día hábil""#, false)
        );
        assert_eq!(
            ranges(r#"{"must": [{"key": "\"a |b\".c"}]}"#),
            is(r#"\"a b\".c"#, r#""\"a b\".c""#, false)
        );
    }

    #[test]
    fn an_open_quote_does_not_take_the_text_after_it() {
        let whole = |marked: &str| {
            let at = place(marked).unwrap_or_else(|| panic!("{marked}"));
            marked.replacen('|', "", 1)[at.whole].to_owned()
        };
        assert_eq!(whole(r#"{"must": [{"|"key": "a"}]}"#), "\"");
        assert_eq!(whole(r#"{"must": [{"ma|, "key": "a"}]}"#), "\"ma");
        assert_eq!(whole("{\"must\": [{\"ma|\n  \"key\": \"a\"}]}"), "\"ma");
        assert_eq!(whole(r#"{"must": [{"ma|}]}"#), "\"ma");
        assert_eq!(whole(r#"{"mu|"#), "\"mu");
        assert_eq!(whole(r#"{"m|ust: []}"#), "\"must");
        assert_eq!(
            words(r#"{"must": [{"|"key": "a"}]}"#),
            ["match", "range"],
            "the object's other names still count"
        );
    }

    #[test]
    fn a_caret_at_any_byte_of_any_start_of_a_filter_is_answered() {
        let text = "{\n  \"must\": [\n    {\"key\": \"\\\"día hábil\\\"\", \"range\": {\"gte\": 1.5, \
                    \"lt\": 2}},\n    {\"should\": [{\"is_empty\": {\"key\": \"a\"}}, {\"has_id\": \
                    [1, \"x\"]}]}\n  ]\n}";
        for end in (0..=text.len()).filter(|end| text.is_char_boundary(*end)) {
            for cursor in 0..=end + 1 {
                if let Some(at) = at(&text[..end], cursor) {
                    assert!(at.whole.start <= at.word.start && at.word.end <= at.whole.end);
                    assert!(text.get(at.whole.clone()).is_some(), "{end} {cursor}");
                    assert!(text.get(at.word.clone()).is_some(), "{end} {cursor}");
                }
            }
        }
    }
}
