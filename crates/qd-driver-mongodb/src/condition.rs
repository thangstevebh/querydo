//! The condition Filter… sets on one key, written into the text of the filter and read back from
//! it. The text is the only place it is kept.

use std::ops::Range;

use bson::{RawBson, RawBsonRef};
use qd_core::Range as Bounds;
use qd_core::{ConditionProblem, DocumentColumn, DocumentComparison, DocumentTextOp, FilterKind};
use qd_core::{TextProblem, TextProblemKind};

use crate::date::{date_text, read_date};
use crate::notation::names::{decimal, object_id, uuid};
use crate::notation::typed::{push_key, push_text, typed};
use crate::notation::{self, Entry, FilterText, Node, Tree, indent, is_number};
use crate::value;

const AND: &str = "$and";
/// The operators whose list holds filters.
pub(crate) const GROUPS: [&str; 3] = [AND, "$or", "$nor"];
const MIDNIGHT: &str = "T00:00:00Z";

/// What the values of a column are, as far as Filter… minds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Text,
    Number,
    Decimal,
    ObjectId,
    Date,
    Bool,
    Uuid,
    /// Several kinds, none known yet, or one that is typed in the notation of `mongosh` only.
    Any,
}

impl Kind {
    pub fn of(column: &DocumentColumn) -> Self {
        match column.type_name.as_str() {
            "string" | "symbol" => Self::Text,
            "int" | "long" | "double" => Self::Number,
            "decimal" => Self::Decimal,
            "objectId" => Self::ObjectId,
            "date" => Self::Date,
            "bool" => Self::Bool,
            "uuid" => Self::Uuid,
            _ => Self::Any,
        }
    }
}

pub(crate) fn filter_kind(column: &DocumentColumn) -> Option<FilterKind> {
    key(column)?;
    Some(match Kind::of(column) {
        Kind::Text => FilterKind::Text,
        Kind::Number | Kind::Decimal => FilterKind::Number,
        Kind::ObjectId | Kind::Uuid => FilterKind::Id,
        Kind::Date => FilterKind::Date,
        Kind::Bool => FilterKind::Bool,
        Kind::Any => FilterKind::Any,
    })
}

pub(crate) fn write(
    text: &str,
    column: &DocumentColumn,
    comparison: &DocumentComparison,
) -> Result<String, ConditionProblem> {
    let key = key(column).ok_or_else(|| ConditionProblem::Key(column.name()))?;
    let value = condition(comparison, Kind::of(column))?;
    let filter = notation::filter(text).map_err(ConditionProblem::Filter)?;
    let mut entry = String::new();
    push_key(&mut entry, &key);
    entry.push_str(": ");
    entry.push_str(&value);
    let Some(root) = &filter.root else {
        let blank = text.trim().is_empty();
        let line = if text.ends_with('\n') { "" } else { "\n" };
        return Ok(match blank {
            true => format!("{{{entry}}}"),
            false => format!("{text}{line}{{{entry}}}"),
        });
    };
    if let Some((node, _)) = place(&root.entries, &key, Kind::of(column)) {
        let (before, after) = (&text[..node.at.start], &text[node.at.end..]);
        return Ok(format!("{before}{value}{after}"));
    }
    let list = |entries: &[Entry]| entries.last().map(at);
    if !root.entries.iter().any(|entry| entry.key == key) {
        let last = list(&root.entries);
        return Ok(append(text, &filter, &root.at, last, &entry));
    }
    // One key cannot be in an object twice.
    let Some(and) = root.entries.iter().find(|entry| entry.key == AND) else {
        let and = format!("{AND}: [{{{entry}}}]");
        let last = list(&root.entries);
        return Ok(append(text, &filter, &root.at, last, &and));
    };
    let Tree::Array(items) = &and.value.tree else {
        return Err(ConditionProblem::Filter(TextProblem {
            kind: TextProblemKind::Syntax(format!("`{AND}` takes a list of conditions")),
            at: and.value.at.clone(),
        }));
    };
    let last = items.last().map(|item| item.at.clone());
    let item = format!("{{{entry}}}");
    Ok(append(text, &filter, &and.value.at, last, &item))
}

pub(crate) fn read(text: &str, column: &DocumentColumn) -> Option<DocumentComparison> {
    let filter = notation::filter(text).ok()?;
    let kind = Kind::of(column);
    let (_, comparison) = place(&filter.root?.entries, &key(column)?, kind)?;
    Some(comparison)
}

/// The key as a filter names it: a path with dots. There is none for the keys without a column, for
/// a key with a dot in its own name, and for one that would be an operator.
pub(crate) fn key(column: &DocumentColumn) -> Option<String> {
    let path = column.path.as_ref()?;
    let named = path.iter().all(|key| !key.contains(['.', '\0']))
        && path.first().is_some_and(|key| !key.starts_with('$'));
    named.then(|| path.join("."))
}

fn at(entry: &Entry) -> Range<usize> {
    entry.key_at.start..entry.value.at.end
}

/// The condition Filter… shows for `key` and replaces: that of the object itself, or the only one
/// of its `$and`.
fn place<'a>(
    entries: &'a [Entry],
    key: &str,
    kind: Kind,
) -> Option<(&'a Node, DocumentComparison)> {
    let of = |entry: &'a Entry| {
        let comparison = (entry.key == key).then(|| said(&entry.value, kind))??;
        Some((&entry.value, comparison))
    };
    if let Some(found) = entries.iter().find_map(of) {
        return Some(found);
    }
    let and = entries.iter().find(|entry| entry.key == AND)?;
    let Tree::Array(items) = &and.value.tree else {
        return None;
    };
    let mut found = items.iter().filter_map(|item| match &item.tree {
        Tree::Object(entries) => match entries.as_slice() {
            [entry] => of(entry),
            _ => None,
        },
        _ => None,
    });
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// `new` at the end of the object or list at `at`, whose last entry is at `last`: after its
/// comments, on a line of its own when the last one has that, with a comma after it when there was
/// one.
fn append(
    text: &str,
    filter: &FilterText,
    at: &Range<usize>,
    last: Option<Range<usize>>,
    new: &str,
) -> String {
    let close = at.end - 1;
    let from = last.as_ref().map_or(at.start + 1, |last| last.end);
    let comments = || {
        let inside = |comment: &&Range<usize>| from <= comment.start && comment.end <= close;
        filter.comments.iter().filter(inside)
    };
    let mut comma = None;
    for (at, _) in text[from..close].match_indices(',') {
        let at = from + at;
        if !comments().any(|comment| comment.contains(&at)) {
            comma = Some(at + 1);
        }
    }
    let comment = comments().next_back();
    let anchor = [Some(from), comma, comment.map(|comment| comment.end)];
    let anchor = anchor.into_iter().flatten().max().unwrap_or(from);
    let own_line = |at: usize| {
        let line = text[..at].rfind('\n').map(|end| end + 1);
        line.is_some_and(|line| text[line..at].trim().is_empty())
    };
    let ends_line = comment.is_some_and(|comment| text[comment.clone()].starts_with("//"));
    let line = match &last {
        Some(last) if own_line(last.start) || ends_line => {
            Some(indent(text, last.start).to_owned())
        }
        None if ends_line || text[from..close].contains('\n') => {
            Some(format!("{}  ", indent(text, at.start)))
        }
        _ => None,
    };
    let mut out = text[..from].to_owned();
    if last.is_some() && comma.is_none() {
        out.push(',');
    }
    out.push_str(&text[from..anchor]);
    match line {
        Some(indent) => {
            out.push('\n');
            out.push_str(&indent);
        }
        None if last.is_some() || comment.is_some() => out.push(' '),
        None => {}
    }
    out.push_str(new);
    if comma.is_some() {
        out.push(',');
    }
    let rest = &text[anchor..close];
    // `{ }` becomes `{a: 1}`.
    if last.is_some() || comment.is_some() || rest.contains('\n') {
        out.push_str(rest);
    }
    out.push_str(&text[close..]);
    out
}

fn condition(comparison: &DocumentComparison, kind: Kind) -> Result<String, ConditionProblem> {
    let value = |field: usize, text: &str| {
        written(text, kind).map_err(|message| ConditionProblem::Value { field, message })
    };
    let lacks = |message| ConditionProblem::Value { field: 0, message };
    Ok(match comparison {
        DocumentComparison::Equals(text) => value(0, text)?,
        DocumentComparison::NotEquals(text) => format!("{{$ne: {}}}", value(0, text)?),
        DocumentComparison::OneOf(texts) => {
            if texts.is_empty() {
                return Err(lacks("Type a value."));
            }
            let values: Result<Vec<_>, _> = texts
                .iter()
                .enumerate()
                .map(|(field, text)| value(field, text))
                .collect();
            format!("{{$in: [{}]}}", values?.join(", "))
        }
        DocumentComparison::Text {
            op,
            text,
            match_case,
        } => {
            if text.is_empty() {
                return Err(lacks("Type the text to find."));
            }
            pattern(*op, text, *match_case)
        }
        DocumentComparison::Range(bounds) => {
            let Bounds { gt, gte, lt, lte } = bounds;
            let mut parts = Vec::new();
            for (name, bound) in [("$gt", gt), ("$gte", gte), ("$lt", lt), ("$lte", lte)] {
                if let Some(text) = bound {
                    parts.push(format!("{name}: {}", value(parts.len(), text)?));
                }
            }
            if parts.is_empty() {
                return Err(lacks("Type a value."));
            }
            format!("{{{}}}", parts.join(", "))
        }
        DocumentComparison::Null => "{$type: 'null'}".to_owned(),
        DocumentComparison::NotNull => "{$ne: null}".to_owned(),
        DocumentComparison::Missing => "{$exists: false}".to_owned(),
        DocumentComparison::NotMissing => "{$exists: true}".to_owned(),
        DocumentComparison::NullOrMissing => "null".to_owned(),
    })
}

/// `text` of the form as a value of the column's kind. What Copy gives for a cell fits as well.
fn written(text: &str, kind: Kind) -> Result<String, &'static str> {
    if kind == Kind::Text {
        let mut out = String::new();
        push_text(&mut out, text);
        return Ok(out);
    }
    let text = text.trim();
    let copied = text.contains('(').then(|| notation::value(text).ok());
    if let Some(Node {
        tree: Tree::Value(value),
        ..
    }) = copied.flatten()
        && shown(&value, kind).is_some()
    {
        return Ok(typed(&value));
    }
    let whole = text.parse::<i64>().is_ok();
    let named = |name: &str| Ok(format!("{name}('{text}')"));
    match kind {
        Kind::Number if whole || (is_number(text) && notation::value(text).is_ok()) => {
            // `+5` and `007` as `mongosh` has them.
            Ok(match notation::value(text) {
                Ok(_) => text.to_owned(),
                Err(_) => text.parse::<i64>().unwrap_or_default().to_string(),
            })
        }
        Kind::Number if matches!(text, "NaN" | "Infinity" | "-Infinity") => Ok(text.to_owned()),
        Kind::Number if is_number(text) => Err("This number does not fit in 64 bits."),
        Kind::Decimal if whole && notation::value(text).is_ok() => Ok(text.to_owned()),
        Kind::Decimal if decimal(text).is_some() => named("NumberDecimal"),
        Kind::Decimal if is_number(text) => Err("This number has more than 34 digits."),
        Kind::Number | Kind::Decimal => Err("Not a number."),
        Kind::ObjectId if object_id(text).is_some() => named("ObjectId"),
        Kind::ObjectId => Err("Not an ObjectId: 24 digits, 0–9 and a–f."),
        Kind::Date => match read_date(text) {
            Some(date) => Ok(typed(&RawBson::DateTime(bson::DateTime::from_millis(
                date.millis,
            )))),
            None => Err("Not a date and time."),
        },
        Kind::Bool if matches!(text, "true" | "false") => Ok(text.to_owned()),
        Kind::Bool => Err("Not true or false."),
        Kind::Uuid if uuid(text).is_some() => named("UUID"),
        Kind::Uuid => Err("Not a UUID."),
        Kind::Text | Kind::Any => any(text),
    }
}

/// A value in the notation of `mongosh`, and otherwise text.
fn any(text: &str) -> Result<String, &'static str> {
    match notation::value(text) {
        Ok(node) if !is_regex(&node) => return Ok(typed(&node.to_bson())),
        Ok(_) => {}
        // Half a value is not taken for text: it would find nothing and say nothing.
        Err(_) if text.starts_with(['{', '[', '\'', '"']) || is_call(text) => {
            return Err("Not a value. Put text in quotes.");
        }
        Err(_) => {}
    }
    let mut out = String::new();
    push_text(&mut out, text);
    Ok(out)
}

fn is_regex(node: &Node) -> bool {
    matches!(node.tree, Tree::Value(RawBson::RegularExpression(_)))
}

/// `ObjectId(…`.
fn is_call(text: &str) -> bool {
    let name = text.strip_prefix("new ").unwrap_or(text);
    name.split_once('(')
        .is_some_and(|(name, _)| notation::names::known(name.trim_end()))
}

fn pattern(op: DocumentTextOp, text: &str, match_case: bool) -> String {
    let mut out = String::from("/");
    if op == DocumentTextOp::StartsWith {
        out.push('^');
    }
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') => {
                // PCRE has `\x{…}`, and `mongosh` passes the pattern on as it is.
                out.push_str(&format!("\\x{{{:x}}}", u32::from(c)));
            }
            c => {
                if is_special(c) {
                    out.push('\\');
                }
                out.push(c);
            }
        }
    }
    if op == DocumentTextOp::EndsWith {
        out.push('$');
    }
    out.push('/');
    if !match_case {
        out.push('i');
    }
    out
}

fn is_special(c: char) -> bool {
    matches!(
        c,
        '\\' | '^' | '$' | '.' | '|' | '?' | '*' | '+' | '(' | ')' | '[' | ']' | '{' | '}' | '/'
    )
}

/// The comparison a value in the text stands for.
fn said(node: &Node, kind: Kind) -> Option<DocumentComparison> {
    let entries = match &node.tree {
        Tree::Value(RawBson::Null) => return Some(DocumentComparison::NullOrMissing),
        Tree::Value(RawBson::RegularExpression(regex)) => {
            return match kind {
                Kind::Text | Kind::Any => text_said(regex.pattern.as_str(), regex.options.as_str()),
                _ => None,
            };
        }
        Tree::Object(entries) if entries.iter().any(|entry| entry.key.starts_with('$')) => entries,
        _ => return shown_node(node, kind).map(DocumentComparison::Equals),
    };
    let is_null = |node: &Node| matches!(node.tree, Tree::Value(RawBson::Null));
    if let [entry] = entries.as_slice() {
        let node = &entry.value;
        match (entry.key.as_str(), &node.tree) {
            ("$eq", _) if is_null(node) => return Some(DocumentComparison::NullOrMissing),
            ("$eq", _) => return shown_node(node, kind).map(DocumentComparison::Equals),
            ("$ne", _) if is_null(node) => return Some(DocumentComparison::NotNull),
            ("$ne", _) => return shown_node(node, kind).map(DocumentComparison::NotEquals),
            ("$in", Tree::Array(items)) if !items.is_empty() => {
                let texts: Option<Vec<_>> =
                    items.iter().map(|item| shown_node(item, kind)).collect();
                return texts.map(DocumentComparison::OneOf);
            }
            ("$exists", Tree::Value(RawBson::Boolean(there))) => {
                return Some(match there {
                    true => DocumentComparison::NotMissing,
                    false => DocumentComparison::Missing,
                });
            }
            ("$type", Tree::Value(value)) => {
                let null = match value {
                    RawBson::String(name) => name == "null",
                    RawBson::Int32(code) => *code == 10,
                    _ => false,
                };
                return null.then_some(DocumentComparison::Null);
            }
            _ => {}
        }
    }
    let mut bounds = Bounds::default();
    for entry in entries {
        let text = shown_node(&entry.value, kind)?;
        match entry.key.as_str() {
            "$gt" => bounds.gt = Some(text),
            "$gte" => bounds.gte = Some(text),
            "$lt" => bounds.lt = Some(text),
            "$lte" => bounds.lte = Some(text),
            _ => return None,
        }
    }
    let twice = (bounds.gt.is_some() && bounds.gte.is_some())
        || (bounds.lt.is_some() && bounds.lte.is_some());
    (!twice).then_some(DocumentComparison::Range(bounds))
}

fn text_said(pattern: &str, options: &str) -> Option<DocumentComparison> {
    let match_case = match options {
        "" => true,
        "i" => false,
        _ => return None,
    };
    let (op, mut rest) = match pattern.strip_prefix('^') {
        Some(rest) => (DocumentTextOp::StartsWith, rest),
        None => (DocumentTextOp::Contains, pattern),
    };
    let mut text = String::new();
    let mut op = op;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        match c {
            '\\' => {
                let escaped = rest.chars().next()?;
                rest = &rest[escaped.len_utf8()..];
                text.push(match escaped {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'x' => {
                        let (code, after) = rest.strip_prefix('{')?.split_once('}')?;
                        rest = after;
                        u32::from_str_radix(code, 16)
                            .ok()
                            .and_then(char::from_u32)?
                    }
                    c if !c.is_alphanumeric() => c,
                    _ => return None,
                });
            }
            '$' if rest.is_empty() && op == DocumentTextOp::Contains => {
                op = DocumentTextOp::EndsWith;
            }
            c if is_special(c) && c != '/' => return None,
            c => text.push(c),
        }
    }
    (!text.is_empty()).then_some(DocumentComparison::Text {
        op,
        text,
        match_case,
    })
}

fn shown_node(node: &Node, kind: Kind) -> Option<String> {
    match &node.tree {
        Tree::Value(value) => shown(value, kind),
        _ if kind == Kind::Any => Some(typed(&node.to_bson())),
        _ => None,
    }
}

/// The text of the form for a value, when the form would write that value back: `400` is no text of
/// a text column.
fn shown(value: &RawBson, kind: Kind) -> Option<String> {
    let whole = |number: f64| number.fract() == 0.0 && number.abs() < 1e15;
    let text = match (kind, value) {
        (_, RawBson::Null | RawBson::RegularExpression(_)) => return None,
        (Kind::Text, RawBson::String(text) | RawBson::Symbol(text)) => text.clone(),
        (Kind::Any, RawBson::String(text)) => match any(text) {
            Ok(written) if written == typed(value) => text.clone(),
            _ => typed(value),
        },
        (Kind::Any, value) => typed(value),
        (Kind::Number | Kind::Decimal, RawBson::Int32(number)) => number.to_string(),
        (Kind::Number | Kind::Decimal, RawBson::Int64(number)) => number.to_string(),
        (Kind::Number | Kind::Decimal, RawBson::Double(number)) if whole(*number) => {
            format!("{number}")
        }
        (Kind::Number | Kind::Decimal, RawBson::Double(number)) if number.is_finite() => {
            typed(value)
        }
        (Kind::Number, RawBson::Double(_)) => typed(value),
        (Kind::Decimal, RawBson::Decimal128(number)) => number.to_string(),
        (Kind::Number, RawBson::Decimal128(number)) => {
            let text = number.to_string();
            text.parse::<i64>().ok().map(|_| text)?
        }
        (Kind::ObjectId, RawBson::ObjectId(id)) => id.to_hex(),
        (Kind::Bool, RawBson::Boolean(value)) => value.to_string(),
        (Kind::Date, RawBson::DateTime(at)) => {
            let text = date_text(at.timestamp_millis());
            let day = text.strip_suffix(MIDNIGHT).map(str::to_owned);
            day.unwrap_or(text)
        }
        (Kind::Uuid, value) => match value.as_raw_bson_ref() {
            RawBsonRef::Binary(binary) => value::uuid(binary.subtype, binary.bytes)?,
            _ => return None,
        },
        _ => return None,
    };
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(path: &[&str], type_name: &str) -> DocumentColumn {
        DocumentColumn {
            path: Some(path.iter().map(|key| (*key).to_owned()).collect()),
            type_name: type_name.to_owned(),
            indexed: false,
        }
    }

    fn equals(text: &str) -> DocumentComparison {
        DocumentComparison::Equals(text.into())
    }

    fn text_op(op: DocumentTextOp, text: &str, match_case: bool) -> DocumentComparison {
        DocumentComparison::Text {
            op,
            text: text.into(),
            match_case,
        }
    }

    fn at_least(text: &str) -> DocumentComparison {
        DocumentComparison::Range(Bounds {
            gte: Some(text.into()),
            ..Bounds::default()
        })
    }

    /// Writes it, and expects to read the same back.
    fn written(text: &str, column: &DocumentColumn, comparison: &DocumentComparison) -> String {
        let after = write(text, column, comparison).unwrap();
        assert_eq!(read(&after, column).as_ref(), Some(comparison), "{after}");
        after
    }

    #[test]
    fn a_column_no_filter_can_name_has_no_kind() {
        assert_eq!(
            filter_kind(&column(&["total"], "decimal")),
            Some(FilterKind::Number)
        );
        assert_eq!(
            filter_kind(&column(&["_id"], "objectId")),
            Some(FilterKind::Id)
        );
        assert_eq!(
            filter_kind(&column(&["items"], "array")),
            Some(FilterKind::Any)
        );
        assert_eq!(filter_kind(&column(&["seen"], "")), Some(FilterKind::Any));
        assert_eq!(filter_kind(&column(&["a.b"], "int")), None);
        let others = DocumentColumn {
            path: None,
            type_name: "object".into(),
            indexed: false,
        };
        assert_eq!(filter_kind(&others), None);
    }

    #[test]
    fn each_comparison_and_kind_as_mongosh_has_it() {
        use DocumentComparison as Is;
        use DocumentTextOp::{Contains, EndsWith, StartsWith};
        let between = |low: &str, high: &str| {
            Is::Range(Bounds {
                gte: Some(low.into()),
                lt: Some(high.into()),
                ..Bounds::default()
            })
        };
        for (type_name, comparison, value) in [
            ("string", equals("paid"), "'paid'"),
            ("string", equals(" it's\n"), r"' it\'s\n'"),
            ("string", equals("5"), "'5'"),
            ("string", equals(""), "''"),
            ("symbol", equals("s"), "'s'"),
            (
                "string",
                Is::NotEquals("WELCOME".into()),
                "{$ne: 'WELCOME'}",
            ),
            (
                "string",
                Is::OneOf(vec!["paid".into(), "sent".into()]),
                "{$in: ['paid', 'sent']}",
            ),
            ("string", text_op(Contains, "hano", false), "/hano/i"),
            ("string", text_op(StartsWith, "Ha", true), "/^Ha/"),
            ("string", text_op(EndsWith, "oi", false), "/oi$/i"),
            (
                "string",
                text_op(Contains, "a.b/c^$\\[1]\n", true),
                r"/a\.b\/c\^\$\\\[1\]\n/",
            ),
            ("string", text_op(Contains, "\u{1}é", true), r"/\x{1}é/"),
            ("string", text_op(StartsWith, "^", true), r"/^\^/"),
            ("string", text_op(EndsWith, "$", true), r"/\$$/"),
            ("string", at_least("a"), "{$gte: 'a'}"),
            ("string", Is::Null, "{$type: 'null'}"),
            ("string", Is::NotNull, "{$ne: null}"),
            ("string", Is::Missing, "{$exists: false}"),
            ("string", Is::NotMissing, "{$exists: true}"),
            ("string", Is::NullOrMissing, "null"),
            ("int", equals("5"), "5"),
            ("long", equals("9007199254740993"), "9007199254740993"),
            ("double", equals("0.5"), "0.5"),
            ("double", equals("NaN"), "NaN"),
            ("double", between("-1.5", "20"), "{$gte: -1.5, $lt: 20}"),
            ("decimal", equals("84.19"), "NumberDecimal('84.19')"),
            ("decimal", at_least("400"), "{$gte: 400}"),
            (
                "decimal",
                Is::OneOf(vec!["1".into(), "2.50".into()]),
                "{$in: [1, NumberDecimal('2.50')]}",
            ),
            (
                "objectId",
                equals("650000000000000000007919"),
                "ObjectId('650000000000000000007919')",
            ),
            (
                "date",
                between("2026-12-01", "2026-12-24T10:30:00Z"),
                "{$gte: ISODate('2026-12-01T00:00:00Z'), $lt: ISODate('2026-12-24T10:30:00Z')}",
            ),
            ("bool", equals("true"), "true"),
            (
                "uuid",
                equals("01234567-89ab-cdef-0123-456789abcdef"),
                "UUID('01234567-89ab-cdef-0123-456789abcdef')",
            ),
            ("mixed", equals("paid"), "'paid'"),
            ("mixed", equals("5"), "5"),
            ("mixed", equals("'5'"), "'5'"),
            ("null", equals("two words"), "'two words'"),
            ("", equals("/home/ann"), "'/home/ann'"),
            ("mixed", equals("NumberLong('5')"), "NumberLong('5')"),
            ("array", equals("['a', 'b']"), "['a', 'b']"),
            ("object", equals("{lat: 1.5}"), "{lat: 1.5}"),
            ("mixed", text_op(Contains, "x", true), "/x/"),
        ] {
            let column = column(&["a"], type_name);
            assert_eq!(
                written("", &column, &comparison),
                format!("{{a: {value}}}"),
                "{type_name} {comparison:?}"
            );
        }
    }

    #[test]
    fn values_are_taken_as_people_type_them() {
        for (type_name, text, value) in [
            ("int", " 5 ", "5"),
            ("int", "007", "7"),
            ("int", "NumberLong('5')", "NumberLong('5')"),
            ("double", "1e3", "1e3"),
            ("decimal", "007.5", "NumberDecimal('007.5')"),
            ("decimal", "3000000000", "3000000000"),
            (
                "decimal",
                "12345678901234567890",
                "NumberDecimal('12345678901234567890')",
            ),
            (
                "decimal",
                "NumberDecimal('84.19')",
                "NumberDecimal('84.19')",
            ),
            (
                "objectId",
                "ObjectId(\"650000000000000000007919\")",
                "ObjectId('650000000000000000007919')",
            ),
            (
                "date",
                "2026-12-24 08:00+07:00",
                "ISODate('2026-12-24T01:00:00Z')",
            ),
            (
                "date",
                "ISODate('2026-12-24')",
                "ISODate('2026-12-24T00:00:00Z')",
            ),
            (
                "uuid",
                "0123456789abcdef0123456789abcdef",
                "UUID('0123456789abcdef0123456789abcdef')",
            ),
            ("string", "ObjectId('x')", r"'ObjectId(\'x\')'"),
            ("mixed", "null", "null"),
            ("mixed", "f(x) = 1", "'f(x) = 1'"),
        ] {
            assert_eq!(
                write("", &column(&["a"], type_name), &equals(text)).unwrap(),
                format!("{{a: {value}}}"),
                "{type_name} {text}"
            );
        }
    }

    #[test]
    fn a_value_of_another_kind_is_not_written() {
        for (type_name, text, message) in [
            ("int", "many", "Not a number."),
            ("int", "", "Not a number."),
            ("int", "1,000", "Not a number."),
            ("int", "0x10", "Not a number."),
            (
                "long",
                "12345678901234567890",
                "This number does not fit in 64 bits.",
            ),
            ("decimal", "", "Not a number."),
            ("decimal", "é", "Not a number."),
            (
                "decimal",
                "1.2345678901234567890123456789012345678",
                "This number has more than 34 digits.",
            ),
            (
                "objectId",
                "6500",
                "Not an ObjectId: 24 digits, 0–9 and a–f.",
            ),
            (
                "objectId",
                "ISODate('2026-12-24')",
                "Not an ObjectId: 24 digits, 0–9 and a–f.",
            ),
            ("date", "yesterday", "Not a date and time."),
            ("date", "2026-02-30", "Not a date and time."),
            ("bool", "yes", "Not true or false."),
            ("uuid", "0123", "Not a UUID."),
            ("mixed", "ObjectId('65", "Not a value. Put text in quotes."),
            ("mixed", "{a: ", "Not a value. Put text in quotes."),
        ] {
            let problem = write("", &column(&["a"], type_name), &equals(text)).unwrap_err();
            let expected = ConditionProblem::Value { field: 0, message };
            assert_eq!(problem, expected, "{type_name} {text}");
        }
        let field = |comparison| match write("", &column(&["a"], "int"), &comparison) {
            Err(ConditionProblem::Value { field, message }) => (field, message),
            other => panic!("{other:?}"),
        };
        let both = Bounds {
            gte: Some("1".into()),
            lte: Some("x".into()),
            ..Bounds::default()
        };
        assert_eq!(field(DocumentComparison::Range(both)), (1, "Not a number."));
        assert_eq!(
            field(DocumentComparison::OneOf(vec![
                "1".into(),
                "2".into(),
                "x".into()
            ])),
            (2, "Not a number.")
        );
        for nothing in [
            DocumentComparison::OneOf(Vec::new()),
            DocumentComparison::Range(Bounds::default()),
        ] {
            assert_eq!(field(nothing), (0, "Type a value."));
        }
        assert_eq!(
            field(text_op(DocumentTextOp::Contains, "", false)),
            (0, "Type the text to find.")
        );
    }

    #[test]
    fn a_new_condition_goes_last_and_the_rest_stays() {
        let total = column(&["total"], "decimal");
        for (before, after) in [
            ("", "{total: {$gte: 400}}"),
            (" \n", "{total: {$gte: 400}}"),
            ("{}", "{total: {$gte: 400}}"),
            ("{ }", "{total: {$gte: 400}}"),
            ("{\n}", "{\n  total: {$gte: 400}\n}"),
            ("{status: 'paid'}", "{status: 'paid', total: {$gte: 400}}"),
            (
                "{ status: 'paid' }",
                "{ status: 'paid', total: {$gte: 400} }",
            ),
            (
                "{status: 'paid', }",
                "{status: 'paid', total: {$gte: 400}, }",
            ),
            (
                "{\n  status: 'paid'\n}\n",
                "{\n  status: 'paid',\n  total: {$gte: 400}\n}\n",
            ),
            (
                "{\n\tstatus: 'paid', // only these, for now\n}",
                "{\n\tstatus: 'paid', // only these, for now\n\ttotal: {$gte: 400},\n}",
            ),
            (
                "{\n  status: 'paid' // only, these\n}",
                "{\n  status: 'paid', // only, these\n  total: {$gte: 400}\n}",
            ),
            (
                "{status: 'paid' /* a, b */, /* c */ }",
                "{status: 'paid' /* a, b */, /* c */ total: {$gte: 400}, }",
            ),
            (
                "{status: 'paid' // x\n}",
                "{status: 'paid', // x\ntotal: {$gte: 400}\n}",
            ),
            ("{ /* all */ }", "{ /* all */ total: {$gte: 400} }"),
            ("{ // all\n}", "{ // all\n  total: {$gte: 400}\n}"),
            ("// paid", "// paid\n{total: {$gte: 400}}"),
            ("/* paid */\n", "/* paid */\n{total: {$gte: 400}}"),
            (
                "{a: {total: 1}, $or: [{total: 1}, {total: 2}]} // é",
                "{a: {total: 1}, $or: [{total: 1}, {total: 2}], total: {$gte: 400}} // é",
            ),
        ] {
            assert_eq!(written(before, &total, &at_least("400")), after, "{before}");
        }
    }

    #[test]
    fn a_condition_of_the_key_is_replaced_in_place() {
        let total = column(&["total"], "decimal");
        for (before, after) in [
            (
                "{total: 5, status: 'paid'}",
                "{total: {$gte: 400}, status: 'paid'}",
            ),
            (
                "{\n  // at least\n  \"total\" : { $gt : 5 } , // the limit\n}",
                "{\n  // at least\n  \"total\" : {$gte: 400} , // the limit\n}",
            ),
            (
                "{$and: [{status: 'paid'}, {total: null}]}",
                "{$and: [{status: 'paid'}, {total: {$gte: 400}}]}",
            ),
        ] {
            assert_eq!(written(before, &total, &at_least("400")), after, "{before}");
        }
        let city = column(&["address", "city"], "string");
        assert_eq!(
            written("{'address.city': /^H/, address: 1}", &city, &equals("Hue")),
            "{'address.city': 'Hue', address: 1}"
        );
        assert_eq!(
            written("{address: {city: 'x'}}", &city, &equals("Hue")),
            "{address: {city: 'x'}, 'address.city': 'Hue'}"
        );
    }

    #[test]
    fn a_condition_that_cannot_be_shown_stays_beside_the_new_one() {
        let total = column(&["total"], "decimal");
        for (before, after) in [
            (
                "{total: {$gte: 400, $type: 'decimal'}}",
                "{total: {$gte: 400, $type: 'decimal'}, $and: [{total: {$gte: 400}}]}",
            ),
            (
                "{total: {$mod: [2, 0]}, $and: []}",
                "{total: {$mod: [2, 0]}, $and: [{total: {$gte: 400}}]}",
            ),
            (
                "{\n  $and: [\n    {total: {$not: {$gt: 5}}}\n  ],\n  total: 'x'\n}",
                "{\n  $and: [\n    {total: {$not: {$gt: 5}}},\n    {total: {$gte: 400}}\n  ],\n  total: 'x'\n}",
            ),
        ] {
            assert_eq!(read(before, &total), None);
            let once = written(before, &total, &at_least("400"));
            assert_eq!(once, after);
            // The next one takes its place there.
            assert_eq!(
                written(&once, &total, &equals("5")),
                after.replace("{total: {$gte: 400}}", "{total: 5}")
            );
        }
        // Two that could be meant: neither is touched.
        let two = "{$and: [{total: 1}, {total: 2}]}";
        assert_eq!(read(two, &total), None);
        assert_eq!(
            written(two, &total, &at_least("400")),
            "{$and: [{total: 1}, {total: 2}], total: {$gte: 400}}"
        );
        let problem = write("{total: 'x', $and: 5}", &total, &equals("5")).unwrap_err();
        let ConditionProblem::Filter(problem) = problem else {
            panic!("{problem:?}");
        };
        assert_eq!(problem.at, 19..20);
    }

    #[test]
    fn what_filter_cannot_show_is_left_alone() {
        for (type_name, value) in [
            ("string", "5"),
            ("string", "{$gte: 'a', $exists: true}"),
            ("string", "{$gt: 'a', $gte: 'b'}"),
            ("string", "{$not: /x/}"),
            ("string", "{$in: []}"),
            ("string", "{$in: ['a', null]}"),
            ("string", "{$in: [/x/]}"),
            ("string", "{$nin: ['a']}"),
            ("string", "{$eq: /x/}"),
            ("string", "{$exists: 1}"),
            ("string", "{$type: 'string'}"),
            ("string", "/a.b/"),
            ("string", "/a|b/i"),
            ("string", "/^a$/"),
            ("string", "/\\d/"),
            ("string", "/a/m"),
            ("string", "/a\\"),
            ("string", "{a: 1}"),
            ("string", "['a']"),
            ("int", "'5'"),
            ("int", "/5/"),
            ("int", "NumberDecimal('0.1')"),
            ("decimal", "Infinity"),
            ("objectId", "'650000000000000000007919'"),
            ("date", "'2026-12-24'"),
            ("bool", "1"),
            ("uuid", "BinData(3, 'AAECAwQFBgcICQoLDA0ODw==')"),
            ("mixed", "{$gte: 5, $mod: [2, 0]}"),
        ] {
            let text = format!("{{a: {value}}}");
            assert_eq!(read(&text, &column(&["a"], type_name)), None, "{text}");
        }
        for text in [
            "",
            "{}",
            "{b: 1}",
            "{a: ",
            "{$and: 5}",
            "{$and: [5, {a: 1, b: 2}]}",
        ] {
            assert_eq!(read(text, &column(&["a"], "int")), None, "{text}");
        }
    }

    #[test]
    fn what_the_user_wrote_another_way_is_shown_too() {
        for (type_name, value, comparison) in [
            ("int", "{$eq: 5}", equals("5")),
            ("int", "NumberLong('5')", equals("5")),
            ("int", "Double(21)", equals("21")),
            ("int", "NumberDecimal('5')", equals("5")),
            ("decimal", "84.19", equals("84.19")),
            ("string", "{$eq: null}", DocumentComparison::NullOrMissing),
            ("string", "{$type: 10}", DocumentComparison::Null),
            ("date", "new Date(0)", equals("1970-01-01")),
            (
                "date",
                "{$date: '2026-12-24T10:30:00Z'}",
                equals("2026-12-24T10:30:00Z"),
            ),
            (
                "string",
                "/a\\-b/",
                text_op(DocumentTextOp::Contains, "a-b", true),
            ),
            (
                "mixed",
                "ObjectId(\"650000000000000000007919\")",
                equals("ObjectId('650000000000000000007919')"),
            ),
        ] {
            let text = format!("{{a: {value}}}");
            assert_eq!(
                read(&text, &column(&["a"], type_name)),
                Some(comparison),
                "{text}"
            );
        }
    }

    #[test]
    fn some_keys_cannot_be_named_by_a_filter() {
        for path in [&["a.b"][..], &["a", "b.c"], &["$x"], &["a\0"]] {
            let column = column(path, "int");
            let problem = write("{}", &column, &equals("5")).unwrap_err();
            assert_eq!(problem, ConditionProblem::Key(column.name()));
            assert_eq!(read("{'a.b': 5}", &column), None);
        }
        let mut other = column(&[], "object");
        other.path = None;
        let problem = write("", &other, &equals("5")).unwrap_err();
        assert_eq!(problem, ConditionProblem::Key("other keys".into()));

        let id = column(&["customer", "$id"], "int");
        assert_eq!(written("", &id, &equals("5")), "{'customer.$id': 5}");
        let odd = column(&["first name"], "int");
        assert_eq!(written("", &odd, &equals("5")), "{'first name': 5}");
    }

    #[test]
    fn a_filter_with_a_mistake_is_not_written_into() {
        let problem = write("{status: paid}", &column(&["a"], "int"), &equals("5")).unwrap_err();
        let ConditionProblem::Filter(problem) = problem else {
            panic!("{problem:?}");
        };
        assert_eq!(problem.at, 9..13);
    }

    #[test]
    fn any_text_to_find_is_shown_as_it_was_typed() {
        let letters: Vec<char> = "ab'\"\\/[](){}^$.|?*+-, \n\r\t\0\u{7f}\u{2028}é日😀x1n"
            .chars()
            .collect();
        let mut seed = 11_usize;
        for round in 0..3000 {
            let text: String = (0..=round % 9)
                .map(|_| {
                    seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    letters[(seed >> 33) % letters.len()]
                })
                .collect();
            let column = column(&[if round % 2 == 0 { "a" } else { "a b" }], "string");
            let mut filter = "{x: 1}".to_owned();
            for op in [
                DocumentTextOp::Contains,
                DocumentTextOp::StartsWith,
                DocumentTextOp::EndsWith,
            ] {
                filter = written(&filter, &column, &text_op(op, &text, round % 3 == 0));
            }
            filter = written(&filter, &column, &equals(&text));
            assert!(filter.starts_with("{x: 1, "), "{filter}");
        }
    }
}
