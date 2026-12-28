//! The notation of `mongosh`, as the user types it in the filter and pipeline fields, read as data.
//! Nothing is run: names, functions and sums are refused at their place in the text.

use std::ops::Range;

use bson::raw::CStr;
use bson::{RawArrayBuf, RawBson, RawDocumentBuf};
use qd_core::{DocumentBytes, PipelineText, StageProblemKind, StageText, TextProblem};
use qd_core::{StageProblem, TextProblemKind};

use crate::date::read_date;
use crate::stages::{check_stage, keeps};

pub(crate) mod layout;
pub(crate) mod names;
pub(crate) mod names_at;
mod places;
mod stage_text;
pub(crate) mod start;
pub(crate) mod typed;
pub(crate) mod view;

pub(crate) type Read<T> = Result<T, TextProblem>;

/// The most levels of a document in MongoDB.
const MOST_LEVELS: usize = 100;

/// A value and its bytes of the text.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Node {
    pub at: Range<usize>,
    pub tree: Tree,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tree {
    Object(Vec<Entry>),
    Array(Vec<Node>),
    Value(RawBson),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Entry {
    pub key: String,
    /// Quotes included.
    pub key_at: Range<usize>,
    pub value: Node,
}

impl Node {
    pub fn to_bson(&self) -> RawBson {
        match &self.tree {
            Tree::Object(entries) => RawBson::Document(document(entries)),
            Tree::Array(items) => {
                let mut array = RawArrayBuf::new();
                for item in items {
                    array.push(item.to_bson());
                }
                RawBson::Array(array)
            }
            Tree::Value(value) => value.clone(),
        }
    }
}

pub(crate) fn document(entries: &[Entry]) -> RawDocumentBuf {
    let mut document = RawDocumentBuf::new();
    for entry in entries {
        // The reader takes no key with a zero byte, the one thing that is no `CStr`.
        if let Ok(key) = <&CStr>::try_from(entry.key.as_str()) {
            document.append(key, entry.value.to_bson());
        }
    }
    document
}

/// The text of a filter.
#[derive(Debug, Default)]
pub(crate) struct FilterText {
    /// `None` for a text of blanks and comments.
    pub root: Option<Root>,
    pub comments: Vec<Range<usize>>,
}

/// Its one object.
#[derive(Debug)]
pub(crate) struct Root {
    pub at: Range<usize>,
    pub entries: Vec<Entry>,
}

pub(crate) fn filter(text: &str) -> Read<FilterText> {
    let mut reader = Reader::new(text);
    reader.blank()?;
    let root = match reader.peek() {
        None => None,
        Some('{') => {
            let node = reader.value()?;
            let Tree::Object(entries) = node.tree else {
                return Err(problem(
                    node.at,
                    "a filter names keys, such as {status: 'paid'}",
                ));
            };
            reader.end("the filter")?;
            Some(Root {
                at: node.at,
                entries,
            })
        }
        Some(_) => {
            let message = if reader.is_shell_call() {
                "write the filter alone, from `{` to `}`"
            } else {
                "a filter is written in braces, such as {status: 'paid'}"
            };
            return Err(problem(reader.token(), message));
        }
    };
    Ok(FilterText {
        root,
        comments: reader.comments,
    })
}

pub(crate) fn pipeline(text: &str) -> PipelineText {
    let mut nodes = Vec::new();
    let mut problem = Reader::new(text).pipeline(&mut nodes).err();
    let mut stages = Vec::new();
    for node in nodes {
        match stage(&node) {
            Ok(stage) => stages.push(stage),
            Err(earlier) => {
                problem = Some(earlier);
                break;
            }
        }
    }
    PipelineText {
        stages,
        problem,
        places: places::places(text),
    }
}

/// One value and nothing else.
pub(crate) fn value(text: &str) -> Read<Node> {
    let mut reader = Reader::new(text);
    let node = reader.value()?;
    reader.end("the value")?;
    Ok(node)
}

/// The text of a change of many documents; `None` for one of blanks and comments.
pub(crate) fn change(text: &str) -> Read<Option<Node>> {
    let mut reader = Reader::new(text);
    reader.blank()?;
    match reader.peek() {
        None => return Ok(None),
        Some('{' | '[') => {}
        Some(_) => {
            let message = if reader.is_shell_call() {
                "write the change alone, from `{` to `}`"
            } else {
                "a change is written in braces, such as {$set: {status: 'paid'}}"
            };
            return Err(problem(reader.token(), message));
        }
    }
    let node = reader.value()?;
    reader.end("the change")?;
    Ok(Some(node))
}

fn stage(node: &Node) -> Read<StageText> {
    let not_one_key = || TextProblem {
        kind: TextProblemKind::Stage(StageProblemKind::NotOneKey),
        at: node.at.clone(),
    };
    let Tree::Object(entries) = &node.tree else {
        return Err(not_one_key());
    };
    let stage = document(entries);
    check_stage(&stage, &mut Vec::new()).map_err(|problem| TextProblem {
        at: place(node, &problem),
        kind: TextProblemKind::Stage(problem.kind),
    })?;
    let [entry] = entries.as_slice() else {
        return Err(not_one_key());
    };
    Ok(StageText {
        keeps: keeps(&entry.key),
        name: entry.key.clone(),
        stage: DocumentBytes(stage.into_bytes()),
        at: node.at.clone(),
    })
}

/// How long the text in quotes is that `text` begins with, closed or not.
fn quoted_len(text: &str, quote: char) -> usize {
    let mut reader = Reader::new(text);
    match reader.quoted() {
        Ok(_) => reader.at,
        Err(problem) if problem.at.start == 0 => problem.at.end,
        // A `\` that stands for nothing: the text goes on to its quote.
        Err(_) => text[1..].find(quote).map_or(text.len(), |end| end + 2),
    }
}

/// The name of the stage a problem is about, or the whole stage when that is what is wrong.
fn place(stage: &Node, problem: &StageProblem) -> Range<usize> {
    let mut node = stage;
    for step in &problem.path {
        let next = match &node.tree {
            Tree::Object(entries) => entries
                .iter()
                .find(|entry| entry.key == *step)
                .map(|entry| &entry.value),
            Tree::Array(items) => step.parse().ok().and_then(|at: usize| items.get(at)),
            Tree::Value(_) => None,
        };
        let Some(next) = next else {
            break;
        };
        node = next;
    }
    match (&node.tree, &problem.kind) {
        (Tree::Object(entries), kind) if *kind != StageProblemKind::NotOneKey => entries
            .first()
            .map_or(node.at.clone(), |entry| entry.key_at.clone()),
        _ => node.at.clone(),
    }
}

fn problem(at: Range<usize>, message: impl Into<String>) -> TextProblem {
    TextProblem {
        kind: TextProblemKind::Syntax(message.into()),
        at,
    }
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
    comments: Vec<Range<usize>>,
    /// Where each bracket that is still open stands.
    open: Vec<usize>,
    /// Where each pair of brackets stands.
    closed: Vec<(usize, usize)>,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            at: 0,
            comments: Vec::new(),
            open: Vec::new(),
            closed: Vec::new(),
        }
    }

    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let next = self.peek()?;
        self.at += next.len_utf8();
        Some(next)
    }

    fn eat(&mut self, wanted: char) -> bool {
        let there = self.peek() == Some(wanted);
        if there {
            self.at += wanted.len_utf8();
        }
        there
    }

    fn take_while(&mut self, wanted: impl Fn(char) -> bool) -> &'a str {
        let rest = self.rest();
        let end = rest.find(|c| !wanted(c)).unwrap_or(rest.len());
        self.at += end;
        &rest[..end]
    }

    /// Spaces and comments.
    fn blank(&mut self) -> Read<()> {
        loop {
            self.take_while(is_space);
            let start = self.at;
            if self.rest().starts_with("//") {
                self.take_while(|c| !is_line_end(c));
            } else if self.rest().starts_with("/*") {
                let Some(end) = self.rest()[2..].find("*/") else {
                    return Err(problem(start..start + 2, "this comment is not closed"));
                };
                self.at += end + 4;
            } else {
                return Ok(());
            }
            self.comments.push(start..self.at);
        }
    }

    fn end(&mut self, what: &str) -> Read<()> {
        self.blank()?;
        match self.peek() {
            None => Ok(()),
            Some(bracket @ ('}' | ']' | ')')) => Err(problem(
                self.token(),
                format!("this `{bracket}` closes nothing"),
            )),
            Some(_) => Err(problem(self.token(), format!("nothing may follow {what}"))),
        }
    }

    /// `db.orders.find(…)`.
    fn is_shell_call(&self) -> bool {
        self.rest().starts_with("db.")
    }

    /// The word at this place, or the one character.
    fn token(&self) -> Range<usize> {
        let rest = self.rest();
        let word = rest.find(|c| !is_name_part(c)).unwrap_or(rest.len());
        let len = match word {
            0 => rest.chars().next().map_or(0, char::len_utf8),
            len => len,
        };
        self.at..self.at + len
    }

    fn pipeline(&mut self, stages: &mut Vec<Node>) -> Read<()> {
        self.blank()?;
        match self.peek() {
            None => Ok(()),
            Some('[') => {
                self.array(stages)?;
                self.end("the pipeline")
            }
            Some('{') => Err(problem(
                self.token(),
                "a pipeline is a list of stages; put `[` before the first one and `]` after the last",
            )),
            Some(_) if self.is_shell_call() => Err(problem(
                self.token(),
                "write the list of stages alone, from `[` to `]`",
            )),
            Some(_) => Err(problem(
                self.token(),
                "a pipeline is a list of stages, such as [{$match: {status: 'paid'}}]",
            )),
        }
    }

    fn value(&mut self) -> Read<Node> {
        self.blank()?;
        let start = self.at;
        let tree = match self.peek() {
            None if self.open.is_empty() => {
                return Err(problem(start..start, "a value is missing here"));
            }
            None => return Err(self.unclosed()),
            Some('{') => self.object()?,
            Some('[') => {
                let mut items = Vec::new();
                self.array(&mut items)?;
                Tree::Array(items)
            }
            Some('\'' | '"') => Tree::Value(RawBson::String(self.quoted()?)),
            Some('/') => Tree::Value(self.regex()?),
            Some(c) if c.is_ascii_digit() || matches!(c, '.' | '-' | '+') => {
                Tree::Value(self.number()?)
            }
            Some(c) if is_name_start(c) => self.word()?,
            Some('`') => {
                return Err(problem(self.token(), "put text in single or double quotes"));
            }
            Some(c @ ('}' | ']' | ')' | ',' | ':')) => {
                return Err(problem(
                    self.token(),
                    format!("a value is missing before this `{c}`"),
                ));
            }
            Some(_) => return Err(self.javascript(start)),
        };
        let at = start..self.at;
        self.blank()?;
        if self.peek().is_some_and(is_operator) {
            return Err(self.javascript(start));
        }
        Ok(Node { at, tree })
    }

    /// Notes the bracket at this place and goes past it.
    fn open(&mut self, most: usize) -> Read<()> {
        if self.open.len() == most {
            return Err(problem(
                self.token(),
                format!("this is more than {MOST_LEVELS} levels deep, and MongoDB takes no more"),
            ));
        }
        self.open.push(self.at);
        self.at += 1;
        Ok(())
    }

    fn close(&mut self) {
        if let Some(open) = self.open.pop() {
            self.closed.push((open, self.at));
        }
        self.at += 1;
    }

    fn array(&mut self, items: &mut Vec<Node>) -> Read<()> {
        self.open(MOST_LEVELS)?;
        self.items(']', items)
    }

    /// The values up to `end`, the bracket that closes them.
    fn items(&mut self, end: char, items: &mut Vec<Node>) -> Read<()> {
        loop {
            self.blank()?;
            match self.peek() {
                Some(c) if c == end => {
                    self.close();
                    return Ok(());
                }
                None | Some('}' | ']' | ')') => return Err(self.unclosed()),
                Some(_) => items.push(self.value()?),
            }
            self.separator(end)?;
        }
    }

    /// A comma, or the end.
    fn separator(&mut self, end: char) -> Read<()> {
        match self.peek() {
            Some(',') => self.at += 1,
            Some(c) if c == end => {}
            None | Some('}' | ']' | ')') => return Err(self.unclosed()),
            Some(_) => {
                return Err(problem(self.token(), "a comma is missing before this"));
            }
        }
        Ok(())
    }

    fn object(&mut self) -> Read<Tree> {
        let start = self.at;
        self.open(MOST_LEVELS)?;
        let mut entries: Vec<Entry> = Vec::new();
        loop {
            self.blank()?;
            match self.peek() {
                Some('}') => {
                    self.close();
                    break;
                }
                // `{` stands where the next object begins, when this one lacks its `}`.
                None | Some(']' | ')' | '{') => return Err(self.unclosed()),
                Some(_) => {}
            }
            let (key, key_at) = self.key()?;
            if entries.iter().any(|entry| entry.key == key) {
                return Err(problem(
                    key_at,
                    format!("the key `{key}` is in this object twice, and only one would count"),
                ));
            }
            let value = self.value()?;
            entries.push(Entry { key, key_at, value });
            self.separator('}')?;
        }
        match names::extended(&entries, start..self.at)? {
            Some(value) => Ok(Tree::Value(value)),
            None => Ok(Tree::Object(entries)),
        }
    }

    /// A key and the colon after it.
    fn key(&mut self) -> Read<(String, Range<usize>)> {
        let start = self.at;
        let bare = !matches!(self.peek(), Some('\'' | '"'));
        let key = match self.peek() {
            Some('\'' | '"') => self.quoted()?,
            Some(c) if is_name_part(c) => self.take_while(is_name_part).to_owned(),
            Some('.' | '[') => return Err(self.javascript(start)),
            _ => return Err(problem(self.token(), "a key is missing here")),
        };
        let at = start..self.at;
        let ends = |c: char| is_space(c) || matches!(c, ':' | ',' | '{' | '}' | '(' | '=' | '/');
        if bare && self.peek().is_some_and(|c| !ends(c)) {
            let more = self.take_while(|c| !ends(c));
            return Err(problem(
                start..self.at,
                format!("a key like this needs quotes: '{key}{more}'"),
            ));
        }
        if key.contains('\0') {
            return Err(problem(at, "a key cannot hold the character \\0"));
        }
        self.blank()?;
        match self.peek() {
            Some(':') => self.at += 1,
            None => return Err(self.unclosed()),
            Some('(') => return Err(self.javascript(start)),
            Some(',' | '}') => return Err(problem(at, format!("`{key}` has no value"))),
            Some(_) => {
                return Err(problem(
                    self.token(),
                    format!("a colon is missing after `{key}`"),
                ));
            }
        }
        Ok((key, at))
    }

    /// The bracket without a partner, when the text ends too early or another bracket is in the
    /// way. That is the innermost one, unless the indents tell that it took the partner of
    /// another: then the other lacks it.
    fn unclosed(&self) -> TextProblem {
        let opener = self.open.last().copied().unwrap_or(self.at);
        let robbed = self.closed.iter().find(|(open, close)| {
            *open > opener
                && self.is_first(*close)
                && self.indent(*close) == self.indent(opener)
                && self.indent(*open) != self.indent(opener)
        });
        let at = robbed.map_or(opener, |(open, _)| *open);
        let bracket = self.text[at..].chars().next().unwrap_or_default();
        let line = self.text[..at].matches('\n').count() + 1;
        problem(
            at..at + bracket.len_utf8(),
            format!("the `{bracket}` on line {line} is not closed"),
        )
    }

    fn line(&self, at: usize) -> usize {
        self.text[..at].rfind('\n').map_or(0, |end| end + 1)
    }

    fn indent(&self, at: usize) -> &'a str {
        indent(self.text, at)
    }

    fn is_first(&self, at: usize) -> bool {
        self.line(at) + self.indent(at).len() == at
    }

    /// The expression at `start`, up to the comma or bracket that ends it.
    fn javascript(&self, start: usize) -> TextProblem {
        let mut reader = Reader::new(self.text);
        reader.at = start;
        let mut levels = 0_usize;
        while let Some(c) = reader.peek() {
            match c {
                '(' | '[' | '{' => levels += 1,
                ')' | ']' | '}' | ',' | ';' if levels == 0 => break,
                ')' | ']' | '}' => levels -= 1,
                '\'' | '"' => {
                    if reader.quoted().is_err() {
                        break;
                    }
                    continue;
                }
                _ => {}
            }
            reader.next();
        }
        let said = self.text[start..reader.at].trim_end_matches(is_space);
        let end = match said.len() {
            0 => reader.token().end,
            len => start + len,
        };
        let date = said.get(..10).filter(|date| read_date(date).is_some());
        let hint = if let Some(date) = date {
            format!("the date in quotes: ISODate(\"{date}\")")
        } else if said.contains("Date") {
            "the date itself, for example ISODate(\"2026-12-23\")".to_owned()
        } else {
            "the value itself".to_owned()
        };
        problem(
            start..end,
            format!("querydo does not run JavaScript here; write {hint}"),
        )
    }

    fn number(&mut self) -> Read<RawBson> {
        let start = self.at;
        let negative = self.eat('-');
        if !negative {
            self.eat('+');
        }
        if self.rest().starts_with("Infinity") {
            self.take_while(is_name_part);
            return match &self.text[start..self.at] {
                "-Infinity" => Ok(RawBson::Double(f64::NEG_INFINITY)),
                "+Infinity" => Ok(RawBson::Double(f64::INFINITY)),
                _ => Err(self.javascript(start)),
            };
        }
        if !self.peek().is_some_and(|c| c.is_ascii_digit() || c == '.') {
            return Err(self.javascript(start));
        }
        self.take_while(|c| c.is_ascii_digit() || c == '.');
        if matches!(self.peek(), Some('e' | 'E')) {
            self.at += 1;
            if !self.eat('-') {
                self.eat('+');
            }
        }
        self.take_while(is_name_part);
        let at = start..self.at;
        let said = &self.text[at.clone()];
        let digits = said.trim_start_matches(['-', '+']);
        if said.contains("...") {
            return Err(self.javascript(start));
        }
        if !is_number(said) || has_leading_zero(digits) {
            return Err(problem(
                at,
                "this is not a number; write one in digits, such as 400, 0.5 or 1e6",
            ));
        }
        let too_large = || {
            problem(
                at.clone(),
                format!("this number does not fit in 64 bits; write NumberDecimal('{said}')"),
            )
        };
        if digits.bytes().all(|b| b.is_ascii_digit()) {
            let Ok(whole) = said.parse::<i64>() else {
                return Err(too_large());
            };
            return Ok(match i32::try_from(whole) {
                Ok(0) if negative => RawBson::Double(-0.0),
                Ok(small) => RawBson::Int32(small),
                Err(_) => RawBson::Int64(whole),
            });
        }
        match said.parse::<f64>() {
            Ok(number) if number.is_finite() => Ok(narrow(number)),
            _ => Err(too_large()),
        }
    }

    fn word(&mut self) -> Read<Tree> {
        let start = self.at;
        let mut name = self.take_while(is_name_part);
        let new = name == "new";
        if new {
            self.blank()?;
            name = self.take_while(is_name_part);
        }
        let mut name_at = self.at - name.len()..self.at;
        while self.rest().starts_with('.') && self.rest()[1..].starts_with(is_name_start) {
            self.at += 1;
            self.take_while(is_name_part);
            name_at.end = self.at;
            name = &self.text[name_at.clone()];
        }
        let end = self.at;
        self.blank()?;
        if self.peek() == Some('(') {
            if !names::known(name) {
                return Err(match names::near(name) {
                    _ if name == "DBRef" => problem(
                        name_at,
                        "querydo does not know `DBRef`; write {$ref: 'collection', $id: …} instead",
                    ),
                    Some(near) => problem(
                        name_at,
                        format!("querydo does not know `{name}`; did you mean `{near}`?"),
                    ),
                    None => self.javascript(start),
                });
            }
            self.open(MOST_LEVELS + 1)?;
            let mut values = Vec::new();
            self.items(')', &mut values)?;
            let end = self.at;
            self.blank()?;
            if self.peek().is_some_and(is_operator) {
                return Err(self.javascript(start));
            }
            self.at = end;
            let call = names::Call {
                text: self.text,
                name,
                new,
                at: start..self.at,
                args: &values,
            };
            return call.made().map(Tree::Value);
        }
        self.at = end;
        let value = match name {
            "MinKey" => RawBson::MinKey,
            "MaxKey" => RawBson::MaxKey,
            _ if new => return Err(self.javascript(start)),
            "true" => RawBson::Boolean(true),
            "false" => RawBson::Boolean(false),
            "null" => RawBson::Null,
            "NaN" => RawBson::Double(f64::NAN),
            "Infinity" => RawBson::Double(f64::INFINITY),
            "undefined" => {
                return Err(problem(
                    name_at,
                    "querydo does not take `undefined`; write null, or {$exists: false} for a missing key",
                ));
            }
            _ if names::known(name) => {
                return Err(problem(
                    name_at,
                    format!("the value of `{name}` is missing, in brackets after it"),
                ));
            }
            _ => {
                self.blank()?;
                if name.contains('.') || self.peek().is_some_and(is_operator) || name == "function"
                {
                    return Err(self.javascript(start));
                }
                return Err(problem(
                    name_at,
                    format!("`{name}` is not a value; put text in quotes: '{name}'"),
                ));
            }
        };
        Ok(Tree::Value(value))
    }

    fn quoted(&mut self) -> Read<String> {
        let start = self.at;
        let quote = self.next();
        let mut out = String::new();
        loop {
            let at = self.at;
            match self.next() {
                None | Some('\n' | '\r') => {
                    let line = self.text[start..at].trim_end_matches(is_space);
                    return Err(problem(
                        start..start + line.len(),
                        "the quote that ends this text is missing",
                    ));
                }
                next if next == quote => return Ok(out),
                Some('\\') => out.extend(self.escape(at)?),
                Some(c) => out.push(c),
            }
        }
    }

    /// What the `\` at `start` stands for with what follows it; nothing for the end of a line.
    fn escape(&mut self, start: usize) -> Read<Option<char>> {
        let c = match self.next() {
            None | Some('\n' | '\u{2028}' | '\u{2029}') => return Ok(None),
            Some('\r') => {
                self.eat('\n');
                return Ok(None);
            }
            Some('n') => '\n',
            Some('t') => '\t',
            Some('r') => '\r',
            Some('b') => '\u{8}',
            Some('f') => '\u{c}',
            Some('v') => '\u{b}',
            Some('0') if !self.peek().is_some_and(|c| c.is_ascii_digit()) => '\0',
            Some(c) if matches!(c, 'x' | 'u') || c.is_ascii_digit() => {
                let code = self.code(c);
                let code = match code {
                    // A character beyond 16 bits is written as two halves.
                    Some(high @ 0xd800..=0xdbff) if self.rest().starts_with("\\u") => {
                        self.at += 2;
                        let low = self.code('u').filter(|low| (0xdc00..=0xdfff).contains(low));
                        low.map(|low| 0x10000 + ((high - 0xd800) << 10) + (low - 0xdc00))
                    }
                    code => code,
                };
                return code.and_then(char::from_u32).map(Some).ok_or_else(|| {
                    problem(
                        start..self.at,
                        "this is not a character; write `\\\\` for a backslash",
                    )
                });
            }
            Some(c) => c,
        };
        Ok(Some(c))
    }

    /// The hex digits after `\x` or `\u`.
    fn code(&mut self, kind: char) -> Option<u32> {
        let is_hex = |digits: &str| digits.bytes().all(|b| b.is_ascii_hexdigit());
        let digits = if kind == 'u' && self.eat('{') {
            let digits = self.take_while(|c| c.is_ascii_hexdigit());
            self.eat('}').then_some(digits)?
        } else {
            let len = match kind {
                'u' => 4,
                'x' => 2,
                _ => return None,
            };
            let digits = self.rest().get(..len).filter(|digits| is_hex(digits))?;
            self.at += len;
            digits
        };
        u32::from_str_radix(digits, 16).ok()
    }

    fn regex(&mut self) -> Read<RawBson> {
        let start = self.at;
        self.at += 1;
        let Some(len) = regex_end(self.rest()) else {
            let line = self.take_while(|c| !is_line_end(c));
            return Err(problem(
                start..start + 1 + line.trim_end_matches(is_space).len(),
                "the `/` that ends this regular expression is missing",
            ));
        };
        let pattern = self.at..self.at + len;
        self.at = pattern.end + 1;
        let flags_at = self.at;
        self.take_while(is_name_part);
        names::regex(
            &self.text[pattern.clone()],
            pattern,
            &self.text[flags_at..self.at],
            flags_at..self.at,
        )
    }
}

/// Where the `/` stands that ends the pattern `text` begins with: not after a `\`, nor in `[…]`.
fn regex_end(text: &str) -> Option<usize> {
    let mut class = false;
    let mut escaped = false;
    for (at, c) in text.char_indices() {
        match c {
            c if is_line_end(c) => return None,
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '[' => class = true,
            ']' => class = false,
            '/' if !class => return Some(at),
            _ => {}
        }
    }
    None
}

/// The blanks at the start of the line `at` is in.
pub(crate) fn indent(text: &str, at: usize) -> &str {
    let line = text[..at].rfind('\n').map_or(0, |end| end + 1);
    let rest = &text[line..];
    let len = rest.find(|c| !matches!(c, ' ' | '\t'));
    &rest[..len.unwrap_or(rest.len())]
}

/// `mongosh` sends a whole number of 32 bits as one, also when it is written `1.0`.
fn narrow(number: f64) -> RawBson {
    let small = number as i32;
    if f64::from(small) == number && !(number == 0.0 && number.is_sign_negative()) {
        RawBson::Int32(small)
    } else {
        RawBson::Double(number)
    }
}

/// Digits with a sign, a point and an exponent at most.
pub(crate) fn is_number(text: &str) -> bool {
    let rest = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (mantissa, exponent) = match rest.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(exponent)),
        None => (rest, None),
    };
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    let mantissa_fits = match mantissa.split_once('.') {
        Some((whole, part)) => {
            digits(whole) && digits(part) && !(whole.is_empty() && part.is_empty())
        }
        None => digits(mantissa) && !mantissa.is_empty(),
    };
    mantissa_fits
        && exponent.is_none_or(|exponent| {
            let exponent = exponent.strip_prefix(['-', '+']).unwrap_or(exponent);
            digits(exponent) && !exponent.is_empty()
        })
}

/// JavaScript reads `010` as 8.
fn has_leading_zero(digits: &str) -> bool {
    digits.len() > 1 && digits.starts_with('0') && digits.as_bytes()[1].is_ascii_digit()
}

fn is_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn is_line_end(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_name_start(c: char) -> bool {
    c.is_alphabetic() || matches!(c, '_' | '$')
}

fn is_name_part(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

/// What goes on after a value in JavaScript, and never in data.
fn is_operator(c: char) -> bool {
    matches!(
        c,
        '+' | '-'
            | '*'
            | '/'
            | '%'
            | '&'
            | '|'
            | '^'
            | '<'
            | '>'
            | '='
            | '?'
            | '.'
            | '('
            | '['
            | '!'
    )
}

#[cfg(test)]
mod tests {
    use bson::{Document, RawDocumentBuf, bson, doc, oid::ObjectId};

    use super::*;

    fn read(text: &str) -> Document {
        let entries = match filter(text) {
            Ok(filter) => filter.root.unwrap().entries,
            Err(problem) => panic!("{text}: {problem} at {:?}", problem.at),
        };
        Document::try_from(document(&entries).as_ref()).unwrap()
    }

    /// The value of `a`.
    fn one(value: &str) -> bson::Bson {
        read(&format!("{{a: {value}}}")).remove("a").unwrap()
    }

    /// What is wrong, and the text it is about.
    fn wrong(text: &str) -> (String, &str) {
        let problem = filter(text).err().unwrap_or_else(|| panic!("{text}"));
        let TextProblemKind::Syntax(message) = problem.kind else {
            panic!("{text}");
        };
        (message, &text[problem.at])
    }

    #[test]
    fn keys_quotes_commas_and_comments() {
        let text = "
            // open orders
            {
              status: 'paid', \"address.city\": \"Hanoi\", // both
              total: {$gte: 400, /* the limit, for now */ $lt: 500},
              $or: [{a: 1}, {b: [true, false, null,]},],
              2: 1, 1: 2, _x9: 0, été: 1, new: 1, true: 2, '': 3,
            } /* end */
        ";
        assert_eq!(
            read(text),
            doc! {
                "status": "paid", "address.city": "Hanoi", "total": { "$gte": 400, "$lt": 500 },
                "$or": [{ "a": 1 }, { "b": [true, false, null] }],
                "2": 1, "1": 2, "_x9": 0, "été": 1, "new": 1, "true": 2, "": 3,
            }
        );
        let keys: Vec<String> = read("{b: 1, 2: 1, a: 1, 1: 1}").keys().cloned().collect();
        assert_eq!(keys, ["b", "2", "a", "1"]);
    }

    #[test]
    fn a_text_of_blanks_and_comments_is_no_filter() {
        for text in ["", " \n\t", "// {a: 1}", "/* {a: 1} */ // x\n"] {
            assert!(filter(text).unwrap().root.is_none(), "{text}");
            assert_eq!(pipeline(text), PipelineText::default());
        }
        assert!(
            filter("{ /* none */ }")
                .unwrap()
                .root
                .unwrap()
                .entries
                .is_empty()
        );
    }

    #[test]
    fn numbers_have_the_kinds_of_mongosh() {
        for (text, value) in [
            ("1", bson!(1)),
            ("+5", bson!(5)),
            ("1.0", bson!(1)),
            ("5.", bson!(5)),
            ("1e3", bson!(1000)),
            ("-2147483648", bson!(i32::MIN)),
            ("2147483648", bson!(2_147_483_648_i64)),
            ("9007199254740993", bson!(9_007_199_254_740_993_i64)),
            ("-9223372036854775808", bson!(i64::MIN)),
            ("1e10", bson!(1e10)),
            (".5", bson!(0.5)),
            ("-5E-7", bson!(-5e-7)),
            ("0.1234567890123456789", bson!(0.123_456_789_012_345_68)),
            ("Infinity", bson!(f64::INFINITY)),
            ("-Infinity", bson!(f64::NEG_INFINITY)),
        ] {
            assert_eq!(one(text), value, "{text}");
        }
        for zero in ["-0", "-0.0"] {
            assert!(one(zero).as_f64().unwrap().is_sign_negative());
        }
        assert!(one("NaN").as_f64().unwrap().is_nan());
    }

    #[test]
    fn text_has_the_escapes_of_javascript() {
        for (text, value) in [
            (r"'x\d\'\u00e9\x41'", "xd'éA"),
            (r"'\u{1f600}\ud83d\ude00'", "😀😀"),
            (r"'\0\n\t\r\b\f\v\\\/'", "\0\n\t\r\u{8}\u{c}\u{b}\\/"),
            ("'a\\\nb\\\r\nc'", "abc"),
            ("\"it's\"", "it's"),
            ("'/* no comment */ // no'", "/* no comment */ // no"),
            ("'日本語'", "日本語"),
        ] {
            assert_eq!(one(text), bson!(value), "{text}");
        }
    }

    fn date(millis: i64) -> bson::Bson {
        bson::DateTime::from_millis(millis).into()
    }

    fn binary(subtype: u8, bytes: &[u8]) -> bson::Bson {
        bson::Binary {
            subtype: subtype.into(),
            bytes: bytes.to_vec(),
        }
        .into()
    }

    fn regex(pattern: &str, options: &str) -> bson::Bson {
        bson::Bson::RegularExpression(bson::Regex {
            pattern: pattern.try_into().unwrap(),
            options: options.try_into().unwrap(),
        })
    }

    #[test]
    fn values_with_a_name() {
        let id = ObjectId::parse_str("650000000000000000007919").unwrap();
        let uuid = binary(
            4,
            b"\x01\x23\x45\x67\x89\xab\xcd\xef\x01\x23\x45\x67\x89\xab\xcd\xef",
        );
        let decimal = |text: &str| bson::Bson::Decimal128(text.parse().unwrap());
        let time = |time, increment| bson::Bson::Timestamp(bson::Timestamp { time, increment });
        let scoped = bson::Bson::JavaScriptCodeWithScope(bson::JavaScriptCodeWithScope {
            code: "x".into(),
            scope: doc! { "b": 1 },
        });
        for (texts, value) in [
            (
                &[
                    "ObjectId('650000000000000000007919')",
                    "new ObjectId ( \"650000000000000000007919\" , )",
                    "{$oid: '650000000000000000007919'}",
                ][..],
                bson!(id),
            ),
            (
                &[
                    "ISODate('2026-12-24T01:02:03.004Z')",
                    "ISODate('2026-12-24 01:02:03.004')",
                    "new ISODate('2026-12-24T08:02:03.004+07:00')",
                    "new Date('2026-12-24T01:02:03.004Z')",
                    "new Date(1798074123004)",
                    "{$date: '2026-12-24T01:02:03.004Z'}",
                    "{$date: {$numberLong: '1798074123004'}}",
                    "{\"$date\": 1798074123004}",
                ],
                date(1_798_074_123_004),
            ),
            (&["new Date('1970-01-01')", "new Date(0)"], date(0)),
            (&["new Date(253402300800000)"], date(253_402_300_800_000)),
            (
                &[
                    "NumberInt(5)",
                    "NumberInt('5')",
                    "Int32(5)",
                    "{$numberInt: '5'}",
                ],
                bson!(5),
            ),
            (
                &[
                    "NumberLong(5)",
                    "NumberLong('5')",
                    "new Long(5)",
                    "{$numberLong: '5'}",
                ],
                bson!(5_i64),
            ),
            (
                &["NumberLong('9007199254740993')", "Long(9007199254740993)"],
                bson!(9_007_199_254_740_993_i64),
            ),
            (
                &[
                    "NumberDecimal('84.190')",
                    "NumberDecimal(84.190)",
                    "Decimal128('84.190')",
                    "{$numberDecimal: '84.190'}",
                ],
                decimal("84.190"),
            ),
            (&["NumberDecimal('1E+6144')"], decimal("1E+6144")),
            (&["NumberDecimal('-Infinity')"], decimal("-Infinity")),
            (
                &["NumberDecimal(12345678901234567890.5)"],
                decimal("12345678901234567890.5"),
            ),
            (
                &["Double(21)", "Double('21')", "{$numberDouble: '21.0'}"],
                bson!(21.0),
            ),
            (&["{$numberDouble: '-Infinity'}"], bson!(f64::NEG_INFINITY)),
            (
                &[
                    "UUID('01234567-89ab-cdef-0123-456789ABCDEF')",
                    "UUID('0123456789abcdef0123456789abcdef')",
                    "BinData(4, 'ASNFZ4mrze8BI0VniavN7w==')",
                    "{$uuid: '01234567-89ab-cdef-0123-456789abcdef'}",
                    "{$binary: {base64: 'ASNFZ4mrze8BI0VniavN7w==', subType: '04'}}",
                    "{$binary: {subType: '4', base64: 'ASNFZ4mrze8BI0VniavN7w=='}}",
                    "{$binary: 'ASNFZ4mrze8BI0VniavN7w==', $type: '04'}",
                ],
                uuid,
            ),
            (
                &[
                    "BinData(0, 'AAEC')",
                    "HexData(0, '000102')",
                    "Binary.createFromBase64('AAEC')",
                    "Binary.createFromBase64('AAEC', 0)",
                ],
                binary(0, &[0, 1, 2]),
            ),
            (
                &["BinData(128, '')", "{$binary: {base64: '', subType: '80'}}"],
                binary(128, &[]),
            ),
            (
                &[
                    "Timestamp({t: 1, i: 2})",
                    "Timestamp({i: 2, t: 1})",
                    "new Timestamp(1, 2)",
                    "{$timestamp: {t: 1, i: 2}}",
                ],
                time(1, 2),
            ),
            (&["Timestamp(4294967295, 0)"], time(u32::MAX, 0)),
            (
                &["MinKey", "MinKey()", "new MinKey()", "{$minKey: 1}"],
                bson::Bson::MinKey,
            ),
            (&["MaxKey", "MaxKey()", "{$maxKey: 1}"], bson::Bson::MaxKey),
            (&["{$undefined: true}"], bson::Bson::Undefined),
            (
                &["Code('x')", "{$code: 'x'}"],
                bson::Bson::JavaScriptCode("x".into()),
            ),
            (
                &["Code('x', {b: 1})", "{$code: 'x', $scope: {b: 1}}"],
                scoped,
            ),
            (
                &["BSONSymbol('x')", "{$symbol: 'x'}"],
                bson::Bson::Symbol("x".into()),
            ),
            (
                &[
                    "/^a b/mi",
                    "BSONRegExp('^a b', 'im')",
                    "new RegExp('^a b', 'mi')",
                    "{$regularExpression: {pattern: '^a b', options: 'im'}}",
                ],
                regex("^a b", "im"),
            ),
            (&[r"/a\/b[/]\]c/"], regex(r"a\/b[/]\]c", "")),
            (&["/a/x"], regex("a", "x")),
        ] {
            for text in texts {
                assert_eq!(one(text), value, "{text}");
            }
        }
        let pointer =
            one("{$dbPointer: {$ref: 'shop.o', $id: ObjectId('650000000000000000007919')}}");
        assert_eq!(
            pointer.to_string(),
            "DbPointer(shop.o, 650000000000000000007919)"
        );
    }

    #[test]
    fn operators_are_not_taken_for_values() {
        assert_eq!(
            read("{a: {$regex: '^x', $options: 'i'}, b: {$type: 'null'}, c: {$ref: 'c', $id: 5}}"),
            doc! {
                "a": { "$regex": "^x", "$options": "i" }, "b": { "$type": "null" },
                "c": { "$ref": "c", "$id": 5 },
            }
        );
        // The server says what is wrong with these.
        assert_eq!(
            read("{a: {$oid: 'x', b: 1}, c: {$gtt: 1}}"),
            doc! { "a": { "$oid": "x", "b": 1 }, "c": { "$gtt": 1 } }
        );
    }

    #[test]
    fn a_bracket_without_a_partner_is_the_one_to_close() {
        for (text, message) in [
            ("{", "the `{` on line 1 is not closed"),
            ("{ cu", "the `{` on line 1 is not closed"),
            ("{a: ", "the `{` on line 1 is not closed"),
            ("{a: {$gte: 400}", "the `{` on line 1 is not closed"),
            (
                "{\n  status: 'paid',\n  total: {$gte: 400\n}",
                "the `{` on line 3 is not closed",
            ),
            (
                "{\n\tstatus: {$in: [\n\t\t1\n\t},\n\tb: 2\n}",
                "the `[` on line 2 is not closed",
            ),
            ("{a: [1, 2}", "the `[` on line 1 is not closed"),
            ("{a: ObjectId('x'}", "the `(` on line 1 is not closed"),
            ("{a: {b: 1], c: 2}", "the `{` on line 1 is not closed"),
        ] {
            let (said, at) = wrong(text);
            assert_eq!(said, message, "{text}");
            assert!(message.contains(&format!("`{at}`")), "{text}: {at}");
        }
        let found = pipeline("[\n  {$match: {a: 1},\n  {$sort: {a: 1}}\n]");
        let problem = found.problem.unwrap();
        assert_eq!(problem.at, 4..5);
        assert!(
            problem
                .to_string()
                .starts_with("the `{` on line 2 is not closed")
        );
    }

    #[test]
    fn javascript_is_refused_and_not_run() {
        const DATE: &str = "querydo does not run JavaScript here; write the date itself, for example ISODate(\"2026-12-23\")";
        const VALUE: &str = "querydo does not run JavaScript here; write the value itself";
        for (text, message, at) in [
            (
                "{placed_at: {$gte: Date.now() - 86400000}}",
                DATE,
                "Date.now() - 86400000",
            ),
            (
                "{a: new Date().getTime(), b: 1}",
                DATE,
                "new Date().getTime()",
            ),
            ("{a: 5 + 1}", VALUE, "5 + 1"),
            ("{a: 'x'.length , b: 1}", VALUE, "'x'.length"),
            ("{a: 'x' + '}'}", VALUE, "'x' + '}'"),
            ("{a: [1][0]}", VALUE, "[1][0]"),
            ("{a: Math.max(1, 2), b: 1}", VALUE, "Math.max(1, 2)"),
            (
                "{a: function() { return 1 }}",
                VALUE,
                "function() { return 1 }",
            ),
            (
                "{a: function f() { return 1 }}",
                VALUE,
                "function f() { return 1 }",
            ),
            ("{a: x => 1}", VALUE, "x => 1"),
            ("{a: -x}", VALUE, "-x"),
            ("{a: !true}", VALUE, "!true"),
            ("{a: (1)}", VALUE, "(1)"),
            ("{a: total.min}", VALUE, "total.min"),
            ("{a: new Foo(1)}", VALUE, "new Foo(1)"),
            ("{a: new }", VALUE, "new"),
            ("{f() { return 1 }}", VALUE, "f() { return 1 }"),
            ("{[a]: 1}", VALUE, "[a]: 1"),
            ("{...x}", VALUE, "...x"),
            ("{a: [...x]}", VALUE, "...x"),
            (
                "{at: 2026-12-24}",
                "querydo does not run JavaScript here; write the date in quotes: ISODate(\"2026-12-24\")",
                "2026-12-24",
            ),
        ] {
            assert_eq!(wrong(text), (message.to_owned(), at), "{text}");
        }
    }

    #[test]
    fn what_is_wrong_is_said_at_its_place() {
        for (text, message, at) in [
            (
                "status: 'paid'",
                "a filter is written in braces, such as {status: 'paid'}",
                "status",
            ),
            (
                "db.orders.find({a: 1})",
                "write the filter alone, from `{` to `}`",
                "db",
            ),
            (
                "{$oid: '650000000000000000007919'}",
                "a filter names keys, such as {status: 'paid'}",
                "{$oid: '650000000000000000007919'}",
            ),
            ("{a: 1}}", "this `}` closes nothing", "}"),
            ("{a: 1}, {b: 1}", "nothing may follow the filter", ","),
            ("{a: 1};", "nothing may follow the filter", ";"),
            ("{a: 1 b: 2}", "a comma is missing before this", "b"),
            ("{a: 1\n 'b': 2}", "a comma is missing before this", "'"),
            ("{a 1}", "a colon is missing after `a`", "1"),
            ("{a = 1}", "a colon is missing after `a`", "="),
            ("{a, b: 1}", "`a` has no value", "a"),
            ("{a: , b: 1}", "a value is missing before this `,`", ","),
            ("{a: }", "a value is missing before this `}`", "}"),
            ("{a: [1,,2]}", "a value is missing before this `,`", ","),
            ("{, a: 1}", "a key is missing here", ","),
            ("{a: 1,, b: 1}", "a key is missing here", ","),
            (
                "{address.city: 'Hue'}",
                "a key like this needs quotes: 'address.city'",
                "address.city",
            ),
            (
                "{first-name: 'Ann'}",
                "a key like this needs quotes: 'first-name'",
                "first-name",
            ),
            (
                "{a: 1, 'a': 2}",
                "the key `a` is in this object twice, and only one would count",
                "'a'",
            ),
            (
                "{status: paid}",
                "`paid` is not a value; put text in quotes: 'paid'",
                "paid",
            ),
            (
                "{city: Ho Chi Minh}",
                "`Ho` is not a value; put text in quotes: 'Ho'",
                "Ho",
            ),
            ("{a: `x`}", "put text in single or double quotes", "`"),
            (
                "{a: 'x, b: 1}  \n",
                "the quote that ends this text is missing",
                "'x, b: 1}",
            ),
            (
                "{a: /x, b: 1}",
                "the `/` that ends this regular expression is missing",
                "/x, b: 1}",
            ),
            (
                "{a: /x/gi}",
                "a regular expression of MongoDB takes the flags i, m, s, u and x, not g",
                "gi",
            ),
            ("{a: /x/ii}", "a flag is written twice", "ii"),
            ("{a: 1 /* x }", "this comment is not closed", "/*"),
            (
                "{a: undefined}",
                "querydo does not take `undefined`; write null, or {$exists: false} for a missing key",
                "undefined",
            ),
            (
                "{a: 12345678901234567890}",
                "this number does not fit in 64 bits; write NumberDecimal('12345678901234567890')",
                "12345678901234567890",
            ),
            (
                "{a: 1e400}",
                "this number does not fit in 64 bits; write NumberDecimal('1e400')",
                "1e400",
            ),
            (
                r"{a: '\ud83d'}",
                "this is not a character; write `\\\\` for a backslash",
                r"\ud83d",
            ),
            (
                r"{a: '\u12'}",
                "this is not a character; write `\\\\` for a backslash",
                r"\u",
            ),
            (
                r"{a: '\1'}",
                "this is not a character; write `\\\\` for a backslash",
                r"\1",
            ),
            (
                r"{'a\0': 1}",
                "a key cannot hold the character \\0",
                r"'a\0'",
            ),
            (
                "{a: ObjectID('650000000000000000007919')}",
                "querydo does not know `ObjectID`; did you mean `ObjectId`?",
                "ObjectID",
            ),
            (
                "{a: DBRef('c', 5)}",
                "querydo does not know `DBRef`; write {$ref: 'collection', $id: …} instead",
                "DBRef",
            ),
            (
                "{a: ObjectId}",
                "the value of `ObjectId` is missing, in brackets after it",
                "ObjectId",
            ),
            (
                "{a: ObjectId()}",
                "`ObjectId` needs the 24 digits of the id",
                "ObjectId()",
            ),
            (
                "{a: ObjectId('6500')}",
                "an ObjectId is 24 digits, 0–9 and a–f",
                "'6500'",
            ),
            (
                "{a: ObjectId('650000000000000000007919', 1)}",
                "`ObjectId` takes one value",
                "1",
            ),
            (
                "{a: {$oid: 5}}",
                "an ObjectId is 24 digits, 0–9 and a–f",
                "5",
            ),
            (
                "{a: ISODate('2026-02-30')}",
                "this is not a date; write one such as 2026-12-23 or 2026-12-23T10:30:00Z",
                "'2026-02-30'",
            ),
            (
                "{a: new Date()}",
                "write the date itself, for example ISODate(\"2026-12-23\")",
                "new Date()",
            ),
            (
                "{a: new Date(2026, 0, 1)}",
                "write the date itself, for example ISODate(\"2026-12-23\")",
                "new Date(2026, 0, 1)",
            ),
            (
                "{a: Date('2026-12-24')}",
                "`Date` needs `new` before it, or write ISODate(…)",
                "Date('2026-12-24')",
            ),
            (
                "{a: new Date('2026-12-24T01:02:03')}",
                "this time has no zone, which `mongosh` takes from its computer; end it with Z for UTC, or with one such as +07:00",
                "'2026-12-24T01:02:03'",
            ),
            (
                "{a: NumberInt(5.7)}",
                "this is not a whole number of 32 bits",
                "5.7",
            ),
            (
                "{a: NumberInt(3000000000)}",
                "this is not a whole number of 32 bits",
                "3000000000",
            ),
            (
                "{a: NumberLong('5x')}",
                "this is not a whole number of 64 bits",
                "'5x'",
            ),
            (
                "{a: NumberLong(9223372036854775807.0)}",
                "this is not a whole number of 64 bits",
                "9223372036854775807.0",
            ),
            (
                "{a: NumberDecimal('')}",
                "this is not a decimal number of up to 34 digits",
                "''",
            ),
            (
                "{a: NumberDecimal('é')}",
                "this is not a decimal number of up to 34 digits",
                "'é'",
            ),
            ("{a: Double('inf')}", "this is not a number", "'inf'"),
            (
                "{a: UUID('0123')}",
                "a UUID is 32 digits, 0–9 and a–f, in groups of 8, 4, 4, 4 and 12",
                "'0123'",
            ),
            ("{a: BinData(0, 'A')}", "this is not Base64", "'A'"),
            (
                "{a: BinData(256, 'AAEC')}",
                "a kind of binary data is a number from 0 to 255",
                "256",
            ),
            (
                "{a: BinData('AAEC')}",
                "`BinData` needs two values: the kind, and the bytes as text",
                "BinData('AAEC')",
            ),
            (
                "{a: Timestamp()}",
                "a Timestamp is two whole numbers, such as Timestamp({t: 1, i: 2})",
                "Timestamp()",
            ),
            (
                "{a: Timestamp(-1, 2)}",
                "this is not a whole number from 0 to 4294967295",
                "-1",
            ),
            (
                "{a: {$minKey: 5}}",
                "this takes the value 1 or true",
                "{$minKey: 5}",
            ),
            ("{a: MinKey(1)}", "`MinKey` takes no value", "1"),
        ] {
            assert_eq!(wrong(text), (message.to_owned(), at), "{text}");
        }
        for number in ["0xff", "1_000", "5n", "010", "1.2.3", "1e", "5px", "1e+"] {
            let text = format!("{{a: {number}, b: 1}}");
            let (message, at) = wrong(&text);
            assert_eq!(
                (message.as_str(), at),
                (
                    "this is not a number; write one in digits, such as 400, 0.5 or 1e6",
                    number
                )
            );
        }
    }

    #[test]
    fn a_text_is_read_to_100_levels() {
        let nested = |levels: usize, inner: &str| {
            format!("{}{inner}{}", "{a: ".repeat(levels), "}".repeat(levels))
        };
        filter(&nested(100, "ObjectId('650000000000000000007919')")).unwrap();
        let too_deep = nested(101, "1");
        let (message, at) = wrong(&too_deep);
        assert_eq!(
            (message.as_str(), at),
            (
                "this is more than 100 levels deep, and MongoDB takes no more",
                "{"
            )
        );
        for bracket in ["{a: ", "[", "Code(", "new Date(", "'", "/*", "\\"] {
            let text = format!("{{a: {}", bracket.repeat(100_000));
            assert!(filter(&text).is_err());
            assert!(pipeline(&format!("[{text}")).problem.is_some());
        }
    }

    #[test]
    fn a_pipeline_keeps_the_place_of_each_stage() {
        let text = "[\n  {$match: {status: 'paid'}}, // paid\n  { $sort: {total: -1} },\n]";
        let read = pipeline(text);
        assert_eq!(read.problem, None);
        let stages: Vec<(&str, &str)> = read
            .stages
            .iter()
            .map(|stage| (stage.name.as_str(), &text[stage.at.clone()]))
            .collect();
        assert_eq!(
            stages,
            [
                ("$match", "{$match: {status: 'paid'}}"),
                ("$sort", "{ $sort: {total: -1} }"),
            ]
        );
        let sent = RawDocumentBuf::from_bytes(read.stages[1].stage.0.clone()).unwrap();
        assert_eq!(
            Document::try_from(sent.as_ref()).unwrap(),
            doc! { "$sort": { "total": -1 } }
        );
    }

    #[test]
    fn a_stage_that_is_not_sent_is_marked_where_its_name_stands() {
        let writes = |stage: &str| StageProblemKind::Writes(stage.into());
        for (text, kind, at, before) in [
            (
                "[{$match: {}}, {$out: 'x'}, {$limit: 1}]",
                writes("$out"),
                "$out",
                1,
            ),
            (
                "[{$unionWith: {coll: 'old', pipeline: [{$match: {}}, {'$merge': 'all'}]}}]",
                writes("$merge"),
                "'$merge'",
                0,
            ),
            (
                "[{$facet: {a: [], '0': [{$lookup: {pipeline: [{$out: 'x'}]}}]}}]",
                writes("$out"),
                "$out",
                0,
            ),
            (
                "[{$grop: {_id: '$status'}}]",
                StageProblemKind::Unknown {
                    stage: "$grop".into(),
                    near: Some("$group"),
                },
                "$grop",
                0,
            ),
            (
                "[{$changeStream: {}}]",
                StageProblemKind::NeverEnds("$changeStream".into()),
                "$changeStream",
                0,
            ),
            (
                "[{$match: {}, $limit: 1}]",
                StageProblemKind::NotOneKey,
                "{$match: {}, $limit: 1}",
                0,
            ),
            ("[{$limit: 1}, {}]", StageProblemKind::NotOneKey, "{}", 1),
            ("['$match']", StageProblemKind::NotOneKey, "'$match'", 0),
            (
                "[{$minKey: 1}]",
                StageProblemKind::NotOneKey,
                "{$minKey: 1}",
                0,
            ),
            (
                "[{$lookup: {pipeline: [{$match: {}}, 5]}}]",
                StageProblemKind::NotOneKey,
                "5",
                0,
            ),
        ] {
            let read = pipeline(text);
            let problem = read.problem.unwrap_or_else(|| panic!("{text}"));
            assert_eq!(problem.kind, TextProblemKind::Stage(kind), "{text}");
            assert_eq!(&text[problem.at], at, "{text}");
            assert_eq!(read.stages.len(), before, "{text}");
        }
    }

    #[test]
    fn the_stages_before_a_problem_can_still_run() {
        let read = pipeline("[{$match: {a: 1}}, {$limit: 5}, {$group: {_id: x}}]");
        assert_eq!(read.stages.len(), 2);
        assert!(
            read.problem
                .unwrap()
                .to_string()
                .starts_with("`x` is not a value")
        );
        // The first problem counts, whatever its kind.
        let read = pipeline("[{$match: {a: 1}}, {$out: 'x'}, {$group: ");
        assert_eq!(read.stages.len(), 1);
        assert!(matches!(
            read.problem.unwrap().kind,
            TextProblemKind::Stage(_)
        ));
    }

    #[test]
    fn a_text_that_is_no_list_is_no_pipeline() {
        for (text, message) in [
            (
                "{$match: {}}",
                "a pipeline is a list of stages; put `[` before the first one and `]` after the last",
            ),
            (
                "db.orders.aggregate([])",
                "write the list of stages alone, from `[` to `]`",
            ),
            (
                "$match",
                "a pipeline is a list of stages, such as [{$match: {status: 'paid'}}]",
            ),
            ("[] []", "nothing may follow the pipeline"),
            ("[{$limit: 1}", "the `[` on line 1 is not closed"),
        ] {
            let problem = pipeline(text).problem.unwrap();
            assert_eq!(problem.kind, TextProblemKind::Syntax(message.into()));
        }
    }

    /// The field is read at every key press.
    #[test]
    fn half_typed_texts_have_a_problem_inside_them() {
        let texts = [
            "{status: 'pa\\u{e9}id', \"été.x\": /^a[/]b/i, /* ü */ total: {$gte: NumberDecimal('84.19')}, // é\n}",
            "{a: new Date('2026-12-24T01:02:03Z'), b: [1.5e-3, -Infinity, 0x], c: Date.now() - 5}",
            "[{$match: {_id: {$oid: '650000000000000000007919'}}}, {$out: '日本'}, {$x: `é`}]",
            "{a: '\\ud83d\\ude00', b: UUID('é'), c: BinData(0, 'é'), d: 12é, é.é: ￿}",
        ];
        for text in texts {
            let ends = text.char_indices().map(|(at, _)| at).chain([text.len()]);
            for end in ends {
                for text in [&text[..end], &text[end..]] {
                    let found = [
                        filter(text).err(),
                        pipeline(text).problem,
                        value(text).err(),
                    ];
                    for problem in found.into_iter().flatten() {
                        assert!(
                            text.get(problem.at.clone()).is_some(),
                            "{text}: {problem:?}"
                        );
                        problem.place(text);
                    }
                }
            }
        }
    }
}
