//! Which names go at the cursor of a filter, a pipeline or a change being typed: the keys of the
//! documents, the stages and the update operators. The text is read as far as it goes, as it is seldom whole while it is typed.

use std::ops::Range;

use qd_core::{DocumentColumn, Name, NameText, NamesAt};

use super::places::places;
use super::stage_text::{OPERATORS, STAGES, Stage};
use super::typed::{push_key, push_text};
use super::{Reader, is_line_end, is_name_part, is_space, quoted_len, regex_end};
use crate::change;
use crate::condition::{GROUPS, Kind, key};
use crate::edit::ID;
use crate::stages::{READ_STAGES, leaves_keys};

pub(crate) fn in_filter(text: &str, cursor: usize, columns: &[DocumentColumn]) -> Option<NamesAt> {
    let cursor = text.floor_char_boundary(cursor);
    Some(
        Scan::new(text, cursor, Scope::Filter, true)
            .caret()?
            .names(columns),
    )
}

pub(crate) fn in_pipeline(
    text: &str,
    cursor: usize,
    columns: &[DocumentColumn],
) -> Option<NamesAt> {
    let cursor = text.floor_char_boundary(cursor);
    let places = places(text);
    let stage = places.iter().rposition(|at| at.start < cursor)?;
    let known = places[..stage]
        .iter()
        .all(|at| name_of(&text[at.clone()]).is_some_and(|name| leaves_keys(&name)));
    // Alone, a stage before it that is not closed does not get in the way.
    let start = places[stage].start;
    let end = places.get(stage + 1).map_or(text.len(), |next| next.start);
    let scan = Scan::new(&text[start..end], cursor - start, Scope::Stage, known);
    let mut names = scan.caret()?.names(columns);
    names.replace = names.replace.start + start..names.replace.end + start;
    Some(names)
}

/// In a change of many documents: an object of operators, or a list of stages.
pub(crate) fn in_change(text: &str, cursor: usize, columns: &[DocumentColumn]) -> Option<NamesAt> {
    let cursor = text.floor_char_boundary(cursor);
    let mut reader = Reader::new(text);
    let is_list = reader.blank().is_ok() && reader.peek() == Some('[');
    let mut names = match is_list {
        true => in_pipeline(text, cursor, columns)?,
        false => Scan::new(text, cursor, Scope::Operators, true)
            .caret()?
            .names(columns),
    };
    // No change of the id is sent, but a stage may leave it out or read it.
    let of_id = |at: usize| {
        let path = columns[at].path.as_deref().unwrap_or_default();
        path.first().is_some_and(|key| key == ID)
    };
    let gives_id = |text: &str| !is_list || text.ends_with(": ") || !text.contains([':', '$']);
    names.names.retain(|it| match it.name {
        Name::Stage { name, .. } => !is_list || change::STAGES.contains(&name),
        Name::Key(at) => !(of_id(at) && gives_id(&it.text)),
    });
    Some(names)
}

/// The first name in the object `text` begins with.
fn name_of(text: &str) -> Option<String> {
    let mut reader = Reader::new(text);
    reader.blank().ok()?;
    if !reader.eat('{') {
        return None;
    }
    reader.blank().ok()?;
    match reader.peek()? {
        '\'' | '"' => reader.quoted().ok(),
        _ => Some(reader.take_while(is_name_part).to_owned()),
    }
}

/// What stands around a value of the kind.
fn frame(kind: Kind) -> (&'static str, &'static str) {
    match kind {
        Kind::Text => ("'", "'"),
        Kind::ObjectId => ("ObjectId('", "')"),
        Kind::Date => ("ISODate('", "')"),
        Kind::Decimal => ("NumberDecimal('", "')"),
        Kind::Uuid => ("UUID('", "')"),
        Kind::Number | Kind::Bool | Kind::Any => ("", ""),
    }
}

struct Caret {
    typed: String,
    word: Range<usize>,
    place: Place,
    /// A colon follows the word.
    has_value: bool,
    /// The other keys of the object.
    taken: Vec<String>,
}

/// What the word at the cursor is to be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Stage,
    /// Of an update; an object has several.
    Operator,
    /// A key compared with a value.
    Condition,
    /// A key and what stands for it: `total: 1`. The cursor goes to a `|` in that, or after it.
    Key(&'static str),
    /// `'total'`
    KeyText,
    /// `'$total'`
    Path,
}

impl Caret {
    fn names(self, columns: &[DocumentColumn]) -> NamesAt {
        let names = match self.place {
            // A stage has one name.
            Place::Stage if !self.taken.is_empty() => Vec::new(),
            Place::Stage => self.stages(&STAGES),
            Place::Operator => self.stages(&OPERATORS),
            _ => {
                let keys = columns.iter().enumerate();
                keys.filter_map(|(at, column)| self.key(at, column))
                    .collect()
            }
        };
        NamesAt {
            typed: self.typed,
            replace: self.word,
            names,
        }
    }

    fn stages(&self, all: &[Stage]) -> Vec<NameText> {
        let there = |stage: &&Stage| !self.taken.iter().any(|name| name == stage.name);
        let stage = all.iter().filter(there).map(|stage| {
            let (text, select) = match self.has_value {
                true => (stage.name.to_owned(), stage.name.len()..stage.name.len()),
                false => stage.text(),
            };
            NameText {
                name: Name::Stage {
                    name: stage.name,
                    does: stage.does,
                },
                text,
                select,
            }
        });
        stage.collect()
    }

    fn key(&self, at: usize, column: &DocumentColumn) -> Option<NameText> {
        let name = key(column).filter(|name| !self.taken.contains(name))?;
        let mut text = String::new();
        let mut cursor = None;
        match self.place {
            Place::KeyText => push_text(&mut text, &name),
            Place::Path => push_text(&mut text, &format!("${name}")),
            _ if self.has_value => push_key(&mut text, &name),
            Place::Key(value) => {
                push_key(&mut text, &name);
                text.push_str(": ");
                let (before, after) = value.split_once('|').unwrap_or((value, ""));
                text.push_str(before);
                cursor = Some(text.len());
                text.push_str(after);
            }
            Place::Condition | Place::Stage | Place::Operator => {
                let (before, after) = frame(Kind::of(column));
                push_key(&mut text, &name);
                text.push_str(": ");
                text.push_str(before);
                cursor = Some(text.len());
                text.push_str(after);
            }
        }
        let cursor = cursor.unwrap_or(text.len());
        Some(NameText {
            name: Name::Key(at),
            text,
            select: cursor..cursor,
        })
    }
}

/// What a value is: an object, a list or a text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// Keys of the documents, and `$and`, `$or`, `$nor`.
    Filter,
    /// The items are filters.
    Filters,
    /// The one name is a stage.
    Stage,
    /// The items are stages.
    Stages,
    /// The names are update operators.
    Operators,
    /// Keys that an operator gives a value of their own kind.
    Set,
    /// Keys of an operator, each with what it takes, which names no other key.
    Values(&'static str),
    /// Under each name, stages.
    Pipelines,
    /// What the stage of that name is given.
    Given(&'static str),
    /// Keys of the documents, each with the value.
    Keys(&'static str),
    /// The names of keys, as text.
    KeyTexts,
    /// `'$total'` is the value of a key.
    Expression,
    Other,
}

impl Scope {
    /// Of the value of `name` in an object.
    fn value(self, name: &str) -> Self {
        match self {
            Self::Filter if GROUPS.contains(&name) => Self::Filters,
            Self::Filter if name == "$expr" => Self::Expression,
            Self::Stage => match name {
                "$match" => Self::Filter,
                "$sort" | "$project" => Self::Keys("1"),
                "$addFields" | "$set" => Self::Keys(""),
                "$unset" => Self::KeyTexts,
                "$facet" => Self::Pipelines,
                _ => {
                    let mut known = READ_STAGES.iter();
                    let known = known.find(|stage| **stage == name);
                    known.map_or(Self::Other, |stage| Self::Given(stage))
                }
            },
            Self::Given(stage) => match (stage, name) {
                ("$lookup" | "$unionWith", "pipeline") => Self::Stages,
                ("$lookup", "localField") | ("$densify", "field") => Self::KeyTexts,
                ("$densify" | "$fill", "partitionByFields") => Self::KeyTexts,
                ("$vectorSearch", "path") => Self::KeyTexts,
                ("$fill" | "$setWindowFields", "sortBy") => Self::Keys("1"),
                ("$fill", "output") => Self::Keys(""),
                ("$geoNear", "query") | ("$vectorSearch", "filter") => Self::Filter,
                ("$rankFusion" | "$scoreFusion", "input") => self,
                ("$rankFusion" | "$scoreFusion", "pipelines") => Self::Pipelines,
                _ => Self::Expression,
            },
            Self::Pipelines => Self::Stages,
            Self::Operators => match name {
                "$set" => Self::Set,
                "$unset" => Self::Values("''"),
                "$rename" => Self::Values("'|'"),
                "$pullAll" => Self::Values("[|]"),
                "$currentDate" => Self::Values("true"),
                "$pop" => Self::Values("1"),
                "$bit" => Self::Values("{|}"),
                _ => Self::Values(""),
            },
            Self::Keys(_) | Self::Expression => Self::Expression,
            _ => Self::Other,
        }
    }

    /// Of the items of a list.
    fn item(self) -> Self {
        match self {
            Self::Filters => Self::Filter,
            Self::Stages => Self::Stage,
            Self::KeyTexts | Self::Expression => self,
            _ => Self::Other,
        }
    }

    /// What the names of an object are.
    fn names(self) -> Option<Place> {
        match self {
            Self::Filter | Self::Set => Some(Place::Condition),
            Self::Stage => Some(Place::Stage),
            Self::Operators => Some(Place::Operator),
            Self::Keys(value) | Self::Values(value) => Some(Place::Key(value)),
            _ => None,
        }
    }

    /// What a text, given without its quotes, is.
    fn text(self, text: &str) -> Option<Place> {
        match self {
            Self::KeyTexts => Some(Place::KeyText),
            Self::Given(_) | Self::Expression => {
                let path = text.starts_with('$') && !text.starts_with("$$");
                path.then_some(Place::Path)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wants {
    Name,
    Colon,
    Value,
    Comma,
}

struct Frame {
    bracket: char,
    scope: Scope,
    /// The keys there are those of the documents. In a list of stages, those of the next one.
    known: bool,
    wants: Wants,
    /// The one whose value comes next.
    name: String,
    /// All but the one at the cursor.
    names: Vec<String>,
}

impl Frame {
    /// Of the value that begins here.
    fn value(&self) -> (Scope, bool) {
        let scope = match (self.bracket, self.wants) {
            ('{', Wants::Value) => self.scope.value(&self.name),
            ('[', _) => self.scope.item(),
            _ => Scope::Other,
        };
        // Those stages read another collection.
        let elsewhere = scope == Scope::Stages && matches!(self.scope, Scope::Given(_));
        (scope, self.known && !elsewhere)
    }
}

impl Frame {
    /// What the names of this object are, when they are known.
    fn offers(&self) -> Option<Place> {
        let place = self.scope.names()?;
        (self.known || matches!(place, Place::Stage | Place::Operator)).then_some(place)
    }
}

struct Scan<'a> {
    text: &'a str,
    cursor: usize,
    at: usize,
    /// The scope of the object the text begins with, and whether its keys are known.
    root: (Scope, bool),
    frames: Vec<Frame>,
    /// Those of `frames` that are open, outermost first.
    open: Vec<usize>,
    /// The frame of the cursor, the word there and what it is to be.
    found: Option<(usize, Range<usize>, Place)>,
    has_value: bool,
}

impl<'a> Scan<'a> {
    fn new(text: &'a str, cursor: usize, scope: Scope, known: bool) -> Self {
        Self {
            text,
            cursor,
            at: 0,
            root: (scope, known),
            frames: Vec::new(),
            open: Vec::new(),
            found: None,
            has_value: false,
        }
    }

    fn caret(mut self) -> Option<Caret> {
        let mut before = 0;
        let mut last_found = false;
        while let Some(token) = self.token()? {
            let first = self.text[token.clone()].chars().next()?;
            let ahead =
                self.cursor < token.start || (self.cursor == token.start && !is_name_part(first));
            if self.found.is_none() && ahead {
                self.blank()?;
            }
            let had = self.found.is_some();
            match first {
                '{' | '[' | '(' => self.opens(first),
                '}' | ']' | ')' | ',' | ':' => {
                    self.has_value |= last_found && first == ':';
                    self.mark(first);
                }
                _ => self.word(token.clone(), before, first)?,
            }
            last_found = !had && self.found.is_some();
            before = token.end;
        }
        if self.found.is_none() {
            self.blank()?;
        }
        let (frame, word, place) = self.found?;
        let said = &self.text[word.clone()];
        let quoted = said.starts_with(['\'', '"']);
        let marks = usize::from(quoted) + usize::from(place == Place::Path);
        let start = (word.start + marks).min(self.cursor);
        Some(Caret {
            typed: self.text[start..self.cursor].replace('\\', ""),
            word,
            place,
            has_value: self.has_value,
            taken: match place {
                Place::KeyText | Place::Path => Vec::new(),
                _ => std::mem::take(&mut self.frames[frame].names),
            },
        })
    }

    /// The cursor is between two words.
    fn blank(&mut self) -> Option<()> {
        let frame = *self.open.last()?;
        let of = &self.frames[frame];
        let place = of
            .offers()
            .filter(|_| of.bracket == '{' && of.wants == Wants::Name)?;
        self.found = Some((frame, self.cursor..self.cursor, place));
        Some(())
    }

    fn opens(&mut self, bracket: char) {
        let (scope, known) = match self.open.last().map(|at| &self.frames[*at]) {
            None if self.frames.is_empty() && bracket == '{' => self.root,
            Some(outer) if bracket != '(' => outer.value(),
            _ => (Scope::Other, false),
        };
        if let Some(outer) = self.open.last() {
            self.frames[*outer].wants = Wants::Comma;
        }
        self.open.push(self.frames.len());
        self.frames.push(Frame {
            bracket,
            scope,
            known,
            wants: match bracket {
                '{' => Wants::Name,
                _ => Wants::Value,
            },
            name: String::new(),
            names: Vec::new(),
        });
    }

    fn mark(&mut self, mark: char) {
        let opener = match mark {
            '}' => '{',
            ']' => '[',
            ')' => '(',
            _ => {
                if let Some(at) = self.open.last() {
                    let frame = &mut self.frames[*at];
                    match (mark, frame.bracket, frame.wants) {
                        (',', '{', _) => frame.wants = Wants::Name,
                        (':', '{', Wants::Colon) => frame.wants = Wants::Value,
                        _ => {}
                    }
                }
                return;
            }
        };
        let own = |at: &usize| self.frames[*at].bracket == opener;
        if let Some(level) = self.open.iter().rposition(own) {
            self.open.truncate(level);
        }
    }

    /// A name, a value or a part of one. `None` when the cursor is in one where no name goes.
    fn word(&mut self, token: Range<usize>, before: usize, first: char) -> Option<()> {
        let said = &self.text[token.clone()];
        let quoted = matches!(first, '\'' | '"');
        let closed = quoted && said.len() > 1 && said.ends_with(first);
        let on = self.found.is_none()
            && match closed {
                true => token.start < self.cursor && self.cursor < token.end,
                false => token.start <= self.cursor && self.cursor <= token.end,
            };
        let Some(at) = self.open.last().copied() else {
            return (!on).then_some(());
        };
        let next_line = self.text[before..token.start].contains(is_line_end);
        let frame = &mut self.frames[at];
        let is_name = frame.bracket == '{'
            && (quoted || is_name_part(first))
            && match frame.wants {
                Wants::Name => true,
                // The comma that should come first may still be missing.
                Wants::Comma => next_line,
                Wants::Colon | Wants::Value => false,
            };
        if on {
            let place = match is_name {
                true => frame.offers(),
                false => {
                    let (scope, known) = frame.value();
                    let text = said.strip_prefix(['\'', '"']);
                    text.and_then(|text| scope.text(text)).filter(|_| known)
                }
            };
            let end = if quoted && !closed {
                self.cursor
            } else {
                token.end
            };
            self.found = Some((at, token.start..end, place?));
        }
        if is_name {
            frame.name = match quoted {
                true => Reader::new(said).quoted().unwrap_or_default(),
                false => said.to_owned(),
            };
            if !on {
                frame.names.push(frame.name.clone());
            }
            frame.wants = Wants::Colon;
            let changes = frame.scope == Scope::Stage && !leaves_keys(&frame.name);
            if let [.., stages, _] = self.open[..]
                && changes
            {
                self.frames[stages].known = false;
            }
        } else if frame.wants == Wants::Value && frame.bracket == '{' && said != "new" {
            frame.wants = Wants::Comma;
        }
        Some(())
    }

    /// The next word, text in quotes, pattern or single character. `None` with the cursor in a
    /// comment, where no key goes.
    fn token(&mut self) -> Option<Option<Range<usize>>> {
        loop {
            let rest = &self.text[self.at..];
            self.at += rest.len() - rest.trim_start_matches(is_space).len();
            let rest = &self.text[self.at..];
            let end = if rest.starts_with("//") {
                rest.find(is_line_end).unwrap_or(rest.len())
            } else if let Some(said) = rest.strip_prefix("/*") {
                said.find("*/").map_or(rest.len(), |end| end + 4)
            } else {
                break;
            };
            let inside = self.at < self.cursor && self.cursor <= self.at + end;
            // Right after `*/` the comment is over.
            let after = rest[..end].ends_with("*/") && self.cursor == self.at + end;
            if inside && !after {
                return None;
            }
            self.at += end;
        }
        let rest = &self.text[self.at..];
        let Some(first) = rest.chars().next() else {
            return Some(None);
        };
        let len = match first {
            '\'' | '"' => quoted_len(rest, first),
            '/' if self.wants_value() => regex_end(&rest[1..]).map_or(1, |end| end + 2),
            c if is_name_part(c) => {
                let word = |c: char| !is_name_part(c) && c != '.';
                rest.find(word).unwrap_or(rest.len())
            }
            c => c.len_utf8(),
        };
        let start = self.at;
        self.at += len.max(1);
        Some(Some(start..self.at))
    }

    fn wants_value(&self) -> bool {
        let frame = self.open.last().map(|at| &self.frames[*at]);
        frame.is_some_and(|frame| frame.wants == Wants::Value || frame.bracket != '{')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn columns() -> Vec<DocumentColumn> {
        [
            ("_id", "objectId"),
            ("customer_id", "objectId"),
            ("status", "string"),
            ("total", "decimal"),
            ("placed_at", "date"),
            ("address", "object"),
            ("address.city", "string"),
            ("number", "int"),
        ]
        .map(|(path, type_name)| DocumentColumn {
            path: Some(path.split('.').map(str::to_owned).collect()),
            type_name: type_name.to_owned(),
            indexed: false,
        })
        .to_vec()
    }

    /// The cursor is at `|`.
    fn at(text: &str) -> Option<NamesAt> {
        let cursor = text.find('|').expect("a cursor");
        in_filter(&text.replacen('|', "", 1), cursor, &columns())
    }

    fn piped(text: &str) -> Option<NamesAt> {
        let cursor = text.find('|').expect("a cursor");
        in_pipeline(&text.replacen('|', "", 1), cursor, &columns())
    }

    fn changed(text: &str) -> Option<NamesAt> {
        let cursor = text.find('|').expect("a cursor");
        in_change(&text.replacen('|', "", 1), cursor, &columns())
    }

    fn called(it: &NameText, columns: &[DocumentColumn]) -> String {
        match it.name {
            Name::Key(at) => columns[at].name(),
            Name::Stage { name, .. } => name.to_owned(),
        }
    }

    /// The text once `name` is chosen, with `|` where the cursor goes, or around what is selected.
    fn chosen(text: &str, name: &str) -> String {
        put(at, text, name)
    }

    fn put(at: impl Fn(&str) -> Option<NamesAt>, text: &str, name: &str) -> String {
        let found = at(text).unwrap_or_else(|| panic!("no names at {text}"));
        let columns = columns();
        let named = |it: &&NameText| called(it, &columns) == name;
        let chosen = found.names.iter().find(named);
        let chosen = chosen.unwrap_or_else(|| panic!("no {name} at {text}"));
        let mut text = text.replacen('|', "", 1);
        let mut put = chosen.text.clone();
        if !chosen.select.is_empty() {
            put.insert(chosen.select.end, '|');
        }
        put.insert(chosen.select.start, '|');
        text.replace_range(found.replace, &put);
        text
    }

    fn names(text: &str) -> Vec<String> {
        let columns = columns();
        let found = at(text).unwrap_or_else(|| panic!("no keys at {text}"));
        let names = found.names.iter().map(|it| called(it, &columns));
        names.collect()
    }

    #[test]
    fn a_key_goes_in_with_what_its_values_are_written_in() {
        for (name, put) in [
            ("customer_id", "{customer_id: ObjectId('|')}"),
            ("status", "{status: '|'}"),
            ("total", "{total: NumberDecimal('|')}"),
            ("placed_at", "{placed_at: ISODate('|')}"),
            ("address.city", "{'address.city': '|'}"),
            ("number", "{number: |}"),
            ("address", "{address: |}"),
        ] {
            assert_eq!(chosen("{|}", name), put);
            assert_eq!(chosen("{cu|}", name), put, "a word begun");
            assert_eq!(chosen("{'cu|'}", name), put, "in quotes");
            assert_eq!(chosen("{\"|\"}", name), put, "in double quotes");
        }
    }

    #[test]
    fn a_key_that_has_its_value_is_replaced_alone() {
        assert_eq!(
            chosen("{stat|us: 'paid'}", "customer_id"),
            "{customer_id|: 'paid'}"
        );
        assert_eq!(
            chosen("{'st|' /* of the order */ : 'paid'}", "address.city"),
            "{'address.city'| /* of the order */ : 'paid'}"
        );
    }

    #[test]
    fn keys_are_known_wherever_a_condition_begins() {
        for text in [
            "{|}",
            "{ |",
            "{\n  status: 'paid',\n  |\n}",
            "{status: 'paid', |}",
            "{status: 'paid', |total: 4}",
            "{\n  status: 'paid'\n  cu|\n}",
            "{$or: [{|}]}",
            "{$or: [{status: 'paid'}, {cu|}]}",
            "{'$and': [{$nor: [{|",
            "// the paid ones\n{|}",
            "{a: /x{2}'/i, |}",
            "{a: 'it\\'s, {', |}",
            "{a: new Date('2026-12-24'), |}",
            "{a: -1.5e-3, |}",
            "{a: [1, {b: 2}], cu|}",
            "{a: ObjectId('x'), /* c */ |}",
            "{a: 1 /* c */, |}",
            "{'cu|",
            "{'cu|\n  total: 4\n}",
        ] {
            assert!(
                names(text).contains(&"customer_id".to_owned()),
                "no keys at {text}"
            );
        }
    }

    #[test]
    fn nothing_is_known_where_no_key_goes() {
        for text in [
            "|",
            "|{}",
            "{}|",
            "cu|",
            "{status: |}",
            "{status: 'pa|'}",
            "{status: pa|}",
            "{status |}",
            "{status: 'paid'|}",
            "{status: 'paid' |}",
            "{status: 'paid' cu|}",
            "{total: 4|}",
            "{total: -|5}",
            "{total: -5|}",
            "{total: {|}}",
            "{total: {$g|: 4}}",
            "{address: {ci|: 'Hanoi'}}",
            "{$or: [|]}",
            "{status: {$in: [|]}}",
            "{items: {$elemMatch: {|}}}",
            "{a: ObjectId('|')}",
            "{a: new Da|}",
            "{a: /cu|/}",
            "{// cu|\n}",
            "{/* cu| */}",
            "{/* cu|",
            "[{|}]",
            "{} {|}",
        ] {
            assert_eq!(at(text), None, "{text}");
        }
    }

    #[test]
    fn the_keys_an_object_has_are_left_out() {
        assert_eq!(
            names("{status: 'paid', |, 'address.city': 'Hanoi'}"),
            [
                "_id",
                "customer_id",
                "total",
                "placed_at",
                "address",
                "number"
            ]
        );
        // Those of another object are not in the way.
        assert!(names("{status: 'paid', $or: [{|}]}").contains(&"status".to_owned()));
        // The word being changed is not one it has.
        assert!(names("{stat|us: 'paid'}").contains(&"status".to_owned()));
    }

    #[test]
    fn what_is_typed_ends_at_the_cursor() {
        let typed = |text: &str| at(text).map(|it| (it.typed, it.replace));
        assert_eq!(typed("{cu|st: 1}"), Some(("cu".into(), 1..5)));
        assert_eq!(typed("{'address.c|'}"), Some(("address.c".into(), 1..12)));
        assert_eq!(typed("{address.c|}"), Some(("address.c".into(), 1..10)));
        assert_eq!(typed("{|}"), Some((String::new(), 1..1)));
        assert_eq!(typed("{'ñé|n'}"), Some(("ñé".into(), 1..8)));
        // An open quote takes no more than what was typed after it.
        assert_eq!(typed("{'cu| }"), Some(("cu".into(), 1..4)));
        // A cursor inside a character of several bytes.
        assert!(in_filter("{é", 2, &columns()).is_some());
        assert!(in_filter("{", 99, &columns()).is_some());
    }

    #[test]
    fn a_key_no_filter_can_name_is_left_out() {
        let column = |path: Option<&[&str]>| DocumentColumn {
            path: path.map(|path| path.iter().map(|key| (*key).to_owned()).collect()),
            type_name: "string".into(),
            indexed: false,
        };
        let columns = [
            column(None),
            column(Some(&["a.b"])),
            column(Some(&["$price"])),
            column(Some(&["day in"])),
        ];
        let found = in_filter("{}", 1, &columns).unwrap();
        assert_eq!(found.names.len(), 1);
        assert_eq!(
            (found.names[0].name, &*found.names[0].text),
            (Name::Key(3), "'day in': ''")
        );
    }

    #[test]
    fn a_stage_goes_where_one_is_named() {
        for (text, put_in) in [
            ("[{$g|}]", "[{$group: {_id: |null|}}]"),
            ("[{|}]", "[{$group: {_id: |null|}}]"),
            ("[{'$g|'}]", "[{$group: {_id: |null|}}]"),
            ("[{gr|}]", "[{$group: {_id: |null|}}]"),
            ("[{$g|", "[{$group: {_id: |null|}"),
            ("[{$ma|tch: {a: 1}}]", "[{$group|: {a: 1}}]"),
            (
                "[\n  {$out: 'x'},\n  {$g|}\n]",
                "[\n  {$out: 'x'},\n  {$group: {_id: |null|}}\n]",
            ),
            // The one before lacks a bracket.
            (
                "[\n  {$match: {a: 1},\n  {$g|}\n]",
                "[\n  {$match: {a: 1},\n  {$group: {_id: |null|}}\n]",
            ),
            (
                "[{$facet: {a: [{$g|}]}}]",
                "[{$facet: {a: [{$group: {_id: |null|}}]}}]",
            ),
            (
                "[{$lookup: {from: 'b', pipeline: [{$limit: 1}, {$g|}]}}]",
                "[{$lookup: {from: 'b', pipeline: [{$limit: 1}, {$group: {_id: |null|}}]}}]",
            ),
            (
                "[{$scoreFusion: {input: {pipelines: {a: [{$g|}]}}}}]",
                "[{$scoreFusion: {input: {pipelines: {a: [{$group: {_id: |null|}}]}}}}]",
            ),
        ] {
            assert_eq!(put(piped, text, "$group"), put_in);
        }
        let all = piped("[{$|}]").unwrap();
        assert_eq!((&*all.typed, all.names.len()), ("$", 37));
        assert!(matches!(
            all.names[11].name,
            Name::Stage {
                name: "$group",
                does: "one document for each _id"
            }
        ));
    }

    #[test]
    fn a_key_goes_in_a_stage_as_the_stage_takes_it() {
        for (text, name, put_in) in [
            (
                "[{$match: {cu|}}]",
                "customer_id",
                "[{$match: {customer_id: ObjectId('|')}}]",
            ),
            (
                "[{$match: {$or: [{|}]}}]",
                "status",
                "[{$match: {$or: [{status: '|'}]}}]",
            ),
            ("[{$sort: {to|}}]", "total", "[{$sort: {total: 1|}}]"),
            ("[{$sort: {to|: -1}}]", "total", "[{$sort: {total|: -1}}]"),
            (
                "[{$project: {total: 1, ci|}}]",
                "address.city",
                "[{$project: {total: 1, 'address.city': 1|}}]",
            ),
            ("[{$set: {to|}}]", "total", "[{$set: {total: |}}]"),
            ("[{$unset: '|'}]", "total", "[{$unset: 'total'|}]"),
            (
                "[{$unset: ['status', 'to|']}]",
                "total",
                "[{$unset: ['status', 'total'|]}]",
            ),
            (
                "[{$group: {_id: '$sta|'}}]",
                "status",
                "[{$group: {_id: '$status'|}}]",
            ),
            (
                "[{$group: {_id: null, n: {$sum: \"$|\"}}}]",
                "total",
                "[{$group: {_id: null, n: {$sum: '$total'|}}}]",
            ),
            (
                "[{$set: {n: {$add: ['$number', '$to|']}}}]",
                "total",
                "[{$set: {n: {$add: ['$number', '$total'|]}}}]",
            ),
            (
                "[{$unwind: '$ci|'}]",
                "address.city",
                "[{$unwind: '$address.city'|}]",
            ),
            (
                "[{$match: {$expr: {$gt: ['$to|', 5]}}}]",
                "total",
                "[{$match: {$expr: {$gt: ['$total'|, 5]}}}]",
            ),
            (
                "[{$lookup: {from: 'b', localField: '|'}}]",
                "customer_id",
                "[{$lookup: {from: 'b', localField: 'customer_id'|}}]",
            ),
            (
                "[{$setWindowFields: {sortBy: {nu|}}}]",
                "number",
                "[{$setWindowFields: {sortBy: {number: 1|}}}]",
            ),
            (
                "[{$facet: {a: [{$sort: {to|}}]}}]",
                "total",
                "[{$facet: {a: [{$sort: {total: 1|}}]}}]",
            ),
        ] {
            assert_eq!(put(piped, text, name), put_in);
        }
        // What is typed of a path begins after its `$`.
        let typed = |text: &str| piped(text).map(|it| (it.typed, it.replace));
        assert_eq!(typed("[{$unwind: '$ad|d'}]"), Some(("ad".into(), 11..17)));
        assert_eq!(typed("[{$unwind: '|$ad'}]"), Some((String::new(), 11..16)));
        assert_eq!(typed("[{$unwind: '$ad|}]"), Some(("ad".into(), 11..15)));
    }

    #[test]
    fn keys_are_known_until_a_stage_changes_them() {
        for before in [
            "",
            "{$match: {a: 1}},",
            "{$limit: 5}, {$set: {a: 1}},",
            "{'$sort': {a: 1}}, // sorted\n",
            "{$unwind: '$items'}, {$lookup: {from: 'b', pipeline: [{$group: {_id: 1}}]}},",
        ] {
            let text = format!("[{before} {{$sort: {{to|}}}}]");
            assert!(piped(&text).is_some(), "{text}");
        }
        for before in [
            "{$group: {_id: '$status'}},",
            "{$group: {_id: 1}}, {$limit: 5},",
            "{$project: {a: 1}},",
            "{$unset: 'total'},",
            "{$count: 'n'},",
            "{$replaceWith: '$address'},",
            "{$grop: {_id: 1}},",
            "$limit,",
            "{},",
            "{$group: {_id: 1},",
        ] {
            for after in ["{$sort: {to|}}", "{$match: {|}}", "{$unwind: '$to|'}"] {
                let text = format!("[{before} {after}]");
                assert_eq!(piped(&text), None, "{text}");
            }
            // The stages are the same after any.
            assert!(piped(&format!("[{before} {{$g|}}]")).is_some());
        }
        for text in [
            // Inside another, a stage changes them for those after it in its list alone.
            "[{$facet: {a: [{$group: {_id: 1}}, {$sort: {to|}}]}}]",
            // The documents of another collection.
            "[{$lookup: {from: 'b', pipeline: [{$sort: {to|}}]}}]",
            "[{$unionWith: {coll: 'b', pipeline: [{$match: {|}}]}}]",
        ] {
            assert_eq!(piped(text), None, "{text}");
        }
        let text = "[{$facet: {a: [{$group: {_id: 1}}], b: [{$sort: {to|}}]}}]";
        assert!(piped(text).is_some());
    }

    #[test]
    fn nothing_goes_elsewhere_in_a_pipeline() {
        for text in [
            "|",
            "[|]",
            "[$g|]",
            "[{$limit: 5}, |]",
            "[{$limit: 5}|]",
            "[{$limit: |}]",
            "[{$limit |}]",
            "[{$match: {}, |}]",
            "[{$match: {status: '$st|'}}]",
            "[{$match: {_id: ObjectId('$|')}}]",
            "[{$group: {|}}]",
            "[{$group: {_id: 'st|'}}]",
            "[{$group: {_id: '$$ROO|T'}}]",
            "[{$group: {_id: {ci|: 1}}}]",
            "[{$lookup: {from: 'cu|'}}]",
            "[{$count: 'to|'}]",
            "[// $g|\n]",
            "[{// $g|\n}]",
            "{$g|}",
        ] {
            let names = piped(text).map(|it| it.names);
            assert!(names.is_none_or(|names| names.is_empty()), "{text}");
        }
    }

    /// Every beginning of a text is read at some key press, with the cursor anywhere in it.
    #[test]
    fn half_a_pipeline_is_no_trouble() {
        let text = "[ // é\n {$match: {'a\\'b': /[/]é/, c: ObjectId('6é')}}, {$facet: {x: \
                    [{$unset: ['é', \"$b\"]}]}}, /* y */ {$group: {_id: '$é'}}, ]";
        for end in (0..=text.len()).filter(|end| text.is_char_boundary(*end)) {
            for cursor in 0..=end + 1 {
                if let Some(found) = in_pipeline(&text[..end], cursor, &columns()) {
                    assert!(text[..end].get(found.replace).is_some());
                }
            }
        }
    }

    #[test]
    fn an_operator_goes_where_a_change_names_one() {
        let names = |text: &str| {
            let found = changed(text)?;
            let names = found.names.iter().map(|it| called(it, &columns()));
            Some(names.collect::<Vec<_>>())
        };
        let first = names("{|}").unwrap();
        assert_eq!(first[..5], ["$set", "$unset", "$inc", "$rename", "$push"]);
        assert_eq!(names("{$|}").unwrap(), first);
        assert_eq!(names("{$s|").unwrap(), first);
        let second = names("{$set: {status: 'paid'}, |}").unwrap();
        assert!(!second.contains(&"$set".to_owned()));
        assert_eq!(second.len(), first.len() - 1);
        assert_eq!(put(changed, "{|}", "$set"), "{$set: {|}}");
        assert_eq!(
            put(changed, "{$i|: {total: 1}}", "$inc"),
            "{$inc|: {total: 1}}"
        );
        // The stages of an update, not those of every pipeline.
        let stages = names("[{|}]").unwrap();
        assert_eq!(stages.len(), change::STAGES.len());
        assert!(!stages.contains(&"$match".to_owned()));
        assert_eq!(names("|"), None);
        assert_eq!(names("{$set: {status: |}}"), None);
        assert_eq!(names("{$set: {address: {|}}}"), None);
    }

    #[test]
    fn a_key_goes_in_a_change_as_its_operator_takes_it() {
        for (text, name, chosen) in [
            ("{$set: {|}}", "status", "{$set: {status: '|'}}"),
            (
                "{$set: {|}}",
                "total",
                "{$set: {total: NumberDecimal('|')}}",
            ),
            (
                "{$set: {|}}",
                "address.city",
                "{$set: {'address.city': '|'}}",
            ),
            ("{$set: {|}}", "number", "{$set: {number: |}}"),
            ("{$inc: {to|}}", "total", "{$inc: {total: |}}"),
            ("{$unset: {|}}", "status", "{$unset: {status: ''|}}"),
            ("{$rename: {|}}", "status", "{$rename: {status: '|'}}"),
            ("{$pullAll: {|}}", "address", "{$pullAll: {address: [|]}}"),
            (
                "{$currentDate: {|}}",
                "placed_at",
                "{$currentDate: {placed_at: true|}}",
            ),
            ("[{$set: {|}}]", "status", "[{$set: {status: |}}]"),
            (
                "[{$set: {total: '$|'}}]",
                "total",
                "[{$set: {total: '$total'|}}]",
            ),
            ("[{$unset: '|'}]", "status", "[{$unset: 'status'|}]"),
        ] {
            assert_eq!(put(changed, text, name), chosen, "{text}");
        }
    }

    #[test]
    fn the_id_is_not_offered_where_it_would_be_changed() {
        let has_id = |text: &str| {
            let names = changed(text).unwrap().names;
            names.iter().any(|it| called(it, &columns()) == "_id")
        };
        for text in [
            "{$set: {|}}",
            "{$inc: {|}}",
            "[{$set: {|}}]",
            "[{$unset: '|'}]",
        ] {
            assert!(!has_id(text), "{text}");
        }
        for text in ["[{$set: {total: '$|'}}]", "[{$project: {|}}]"] {
            assert!(has_id(text), "{text}");
        }
    }
}
