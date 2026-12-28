//! Making and dropping an index: what is sent, how `mongosh` says it, and what the server says of
//! it. What the definition alone shows to be wrong is refused here, before the server is asked.

use std::time::Duration;

use bson::raw::CString;
use bson::spec::ElementType;
use bson::{DateTime, RawBsonRef, RawDocument, RawDocumentBuf, rawdoc};
use qd_core::{
    DocumentBatch, DocumentBytes, DocumentIndex, IndexBuilding, IndexClash, IndexCommand,
    IndexDrop, IndexKey, IndexPart, IndexProblem, IndexRefusal, KeyOrder, NewDocumentIndex, Result,
};

use crate::catalog;
use crate::edit::{ID, named, push_document, told};
use crate::notation::typed::{push_entries, push_text};
use crate::value::CUT_OFF;
use crate::wire::{Refusal, number, unreadable};

const TEXT: &str = "text";
const HASHED: &str = "hashed";
/// What a key can be besides ascending and descending.
const SPECIAL: [&str; 3] = [TEXT, "2dsphere", HASHED];
/// The index that every collection has.
pub(crate) const OF_THE_ID: &str = "_id_";
/// To `dropIndexes` it is every index.
const EVERY: &str = "*";
/// The keys of a pointer to another document, the only ones that begin with `$`.
const POINTER: [&str; 3] = ["$ref", "$id", "$db"];
/// What the condition of an index can ask of a key. `$exists` only with `true`.
const CONDITIONS: [&str; 11] = [
    "$eq",
    "$gt",
    "$gte",
    "$lt",
    "$lte",
    "$in",
    "$all",
    "$type",
    "$exists",
    "$geoWithin",
    "$geoIntersects",
];
const FILTER: &str = "partialFilterExpression";
const EXPIRY: &str = "expireAfterSeconds";
/// The most characters of what the server says.
const ACCOUNT: usize = 300;

/// In the order of a list.
pub(crate) fn orders() -> Vec<KeyOrder> {
    let special = SPECIAL.map(|kind| KeyOrder::Special(kind.to_owned()));
    let mut orders = vec![KeyOrder::Ascending, KeyOrder::Descending];
    orders.extend(special);
    orders
}

pub(crate) fn command(
    collection: &str,
    index: &NewDocumentIndex,
) -> Result<IndexCommand, IndexProblem> {
    if index.keys.is_empty() {
        return Err(problem(IndexPart::Keys, "Name a key for the index."));
    }
    let mut keys = RawDocumentBuf::new();
    for (at, key) in index.keys.iter().enumerate() {
        check_key(&index.keys, at).map_err(|said| problem(IndexPart::Key(at), said))?;
        let path = CString::try_from(key.path.as_str())
            .map_err(|_| problem(IndexPart::Key(at), "A key can't have a zero byte in it."))?;
        match &key.order {
            KeyOrder::Ascending => keys.append(path, 1),
            KeyOrder::Descending => keys.append(path, -1),
            KeyOrder::Special(kind) => keys.append(path, kind.as_str()),
        }
    }
    if index.unique && index.keys.iter().any(|key| is(key, HASHED)) {
        let said = "An index with a hashed key can't be unique.";
        return Err(problem(IndexPart::Unique, said));
    }
    let name = match index.name.as_str() {
        "" => usual_name(&index.keys),
        name => name.to_owned(),
    };
    may_name(&name).map_err(|said| problem(IndexPart::Name, said))?;
    let mut definition = rawdoc! { "key": keys, "name": name.as_str() };
    if index.unique {
        definition.append(bson::cstr!("unique"), true);
    }
    if let Some(filter) = &index.filter {
        let filter = RawDocument::from_bytes(&filter.0)
            .map_err(|_| problem(IndexPart::Filter, "This condition cannot be read."))?;
        if let Some(other) = not_in_an_index(filter, 0) {
            let said = format!(
                "The condition of an index can't have {other}. It can compare with $eq, $gt, \
                 $gte, $lt, $lte, $in, $type and $exists: true, and join these with $and and $or."
            );
            return Err(problem(IndexPart::Filter, said));
        }
        definition.append(bson::cstr!("partialFilterExpression"), filter);
    }
    if let Some(after) = index.expires_after_seconds {
        let after =
            check_expiry(&index.keys, after).map_err(|said| problem(IndexPart::Expiry, said))?;
        definition.append(bson::cstr!("expireAfterSeconds"), after);
    }
    let definition = DocumentBytes(definition.into_bytes());
    Ok(IndexCommand {
        text: text(collection, &definition, "\n  "),
        name,
        expires: index.expires_after_seconds.is_some(),
        definition,
    })
}

fn problem(part: IndexPart, said: impl Into<String>) -> IndexProblem {
    IndexProblem {
        part,
        said: said.into(),
    }
}

fn is(key: &IndexKey, kind: &str) -> bool {
    matches!(&key.order, KeyOrder::Special(order) if order == kind)
}

fn check_key(keys: &[IndexKey], at: usize) -> Result<(), String> {
    let (key, before) = (&keys[at], &keys[..at]);
    let path = key.path.as_str();
    if path.is_empty() {
        return Err("Name this key.".into());
    }
    let mut parts = path.split('.');
    if path == "$**" || path.ends_with(".$**") {
        // One of 200,000 orders took all the memory of a server.
        return Err(
            "querydo makes no index on every key ($**): it can take all the memory of the server."
                .into(),
        );
    }
    if parts.clone().any(str::is_empty) {
        return Err(format!("{path} has a dot without a name beside it."));
    }
    if let Some(part) = parts.find(|part| part.starts_with('$') && !POINTER.contains(part)) {
        return Err(format!(
            "{part} is no key: the name of a key can't start with $ here."
        ));
    }
    if before.iter().any(|other| other.path == path) {
        return Err(format!("{path} is in this index already."));
    }
    if keys.len() == 1 && path == ID && key.order == KeyOrder::Descending {
        return Err("_id has an index already, which is read in both directions.".into());
    }
    let KeyOrder::Special(kind) = &key.order else {
        return Ok(());
    };
    if !SPECIAL.contains(&kind.as_str()) {
        return Err(format!("querydo makes no index of the kind {kind}."));
    }
    if kind == HASHED && before.iter().any(|other| is(other, HASHED)) {
        return Err("Only one key of an index can be hashed.".into());
    }
    if kind == TEXT && before.iter().rev().skip(1).any(|other| is(other, TEXT)) {
        let next = before.last().is_some_and(|last| is(last, TEXT));
        if !next {
            return Err("The text keys of an index stand one after another.".into());
        }
    }
    let other = before.iter().find_map(|other| match &other.order {
        KeyOrder::Special(other) if other != kind => Some(other),
        _ => None,
    });
    match other {
        Some(other) => Err(format!("One index can't have both {other} and {kind}.")),
        None => Ok(()),
    }
}

fn check_expiry(keys: &[IndexKey], after: u64) -> Result<i32, String> {
    let [key] = keys else {
        return Err("Only an index on one key can delete documents after a time.".into());
    };
    if let KeyOrder::Special(kind) = &key.order {
        // The server takes the index, and never deletes by it.
        return Err(format!(
            "An index of the kind {kind} can't delete documents after a time: it holds no dates."
        ));
    }
    if key.path == ID {
        return Err("MongoDB does not delete documents after a time by _id.".into());
    }
    i32::try_from(after)
        .map_err(|_| "The longest time is 2,147,483,647 seconds, about 68 years.".into())
}

/// `status_1_placed_at_-1`, as the server's own tools name an index.
fn usual_name(keys: &[IndexKey]) -> String {
    let parts = keys.iter().map(|key| match &key.order {
        KeyOrder::Ascending => format!("{}_1", key.path),
        KeyOrder::Descending => format!("{}_-1", key.path),
        KeyOrder::Special(kind) => format!("{}_{kind}", key.path),
    });
    parts.collect::<Vec<_>>().join("_")
}

/// Whether an index can be made with this name, or dropped by it.
fn may_name(name: &str) -> Result<(), String> {
    match name {
        EVERY => Err("* stands for every index, so it can't be the name of one.".into()),
        OF_THE_ID => Err("_id_ is the name of the index that every collection has.".into()),
        name if name.contains('\0') => Err("A name can't have a zero byte in it.".into()),
        _ => Ok(()),
    }
}

/// The first part of `filter` that the condition of an index can't have.
fn not_in_an_index(filter: &RawDocument, level: usize) -> Option<String> {
    if level > 100 {
        return Some("so many levels".into());
    }
    filter.iter().flatten().find_map(|(key, value)| {
        let key = key.as_str();
        match (key, value) {
            ("$and" | "$or", RawBsonRef::Array(parts)) => {
                parts.into_iter().flatten().find_map(|part| match part {
                    RawBsonRef::Document(part) => not_in_an_index(part, level + 1),
                    _ => Some(key.to_owned()),
                })
            }
            ("$comment", _) => None,
            (key, _) if key.starts_with('$') => Some(key.to_owned()),
            (_, value) => not_for_a_key(value),
        }
    })
}

fn not_for_a_key(value: RawBsonRef<'_>) -> Option<String> {
    let pattern = |value: &RawBsonRef<'_>| {
        let is = value.element_type() == ElementType::RegularExpression;
        is.then(|| "a pattern".to_owned())
    };
    let RawBsonRef::Document(asked) = value else {
        return pattern(&value);
    };
    let first = asked.iter().flatten().next();
    let compares = first
        .is_some_and(|(key, _)| key.as_str().starts_with('$') && !POINTER.contains(&key.as_str()));
    if !compares {
        return None;
    }
    asked.iter().flatten().find_map(|(operator, value)| {
        let operator = operator.as_str();
        if !CONDITIONS.contains(&operator) {
            return Some(operator.to_owned());
        }
        match (operator, value) {
            ("$exists", RawBsonRef::Boolean(true)) => None,
            ("$exists", _) => {
                let wanted = number(asked, operator).is_some_and(|number| number != 0);
                (!wanted).then(|| "$exists: false".to_owned())
            }
            (_, value) => pattern(&value),
        }
    })
}

/// `db.orders.createIndex(…)`. `line` goes in front of the keys, and in front of the rest.
fn text(collection: &str, definition: &DocumentBytes, line: &str) -> String {
    let mut out = named(collection);
    out.push_str(".createIndex(");
    out.push_str(line);
    let Ok(definition) = RawDocument::from_bytes(&definition.0) else {
        return out;
    };
    push_document(&mut out, typed_keys(definition).as_bytes());
    out.push(',');
    out.push_str(if line.is_empty() { " " } else { line });
    let name = definition.iter_elements().filter_map(|element| {
        let element = element.ok()?;
        (element.key().as_str() == "name").then_some(Some(element))
    });
    let others = definition.iter_elements().map(|element| element.ok());
    let others = others.filter(|option| {
        let said = option.as_ref().is_some_and(|option| {
            let key = option.key().as_str();
            matches!(key, "v" | "key" | "name" | "ns") || is_usual(key, option.value().ok())
        });
        !said
    });
    push_entries(&mut out, name.chain(others), 0);
    out.push(')');
    out
}

/// The keys as they were typed: a text index has two keys of its own in the place of the user's,
/// which are in `weights`.
fn typed_keys(definition: &RawDocument) -> RawDocumentBuf {
    let mut keys = RawDocumentBuf::new();
    let own = definition.get_document("key").ok();
    for (key, order) in own.into_iter().flatten().flatten() {
        match key.as_str() {
            "_fts" => {
                let weights = definition.get_document("weights").ok();
                for (path, _) in weights.into_iter().flatten().flatten() {
                    keys.append(path, TEXT);
                }
            }
            "_ftsx" => {}
            // Older shells have only one kind of number, and mean the same.
            _ => match order {
                RawBsonRef::Double(order) if order.fract() == 0.0 && order.abs() < 1e9 => {
                    keys.append(key, order as i32);
                }
                order => keys.append(key, order),
            },
        }
    }
    keys
}

/// What the server puts into every index of a kind by itself.
fn is_usual(option: &str, value: Option<RawBsonRef<'_>>) -> bool {
    let is_number = |value: RawBsonRef<'_>, wanted: f64| match value {
        RawBsonRef::Int32(number) => f64::from(number) == wanted,
        RawBsonRef::Int64(number) => number as f64 == wanted,
        RawBsonRef::Double(number) => number == wanted,
        _ => false,
    };
    match (option, value) {
        ("default_language", Some(RawBsonRef::String(language))) => language == "english",
        ("language_override", Some(RawBsonRef::String(key))) => key == "language",
        ("textIndexVersion" | "2dsphereIndexVersion", Some(version)) => is_number(version, 3.0),
        ("weights", Some(RawBsonRef::Document(weights))) => {
            let mut weights = weights.iter().flatten();
            weights.all(|(_, weight)| is_number(weight, 1.0))
        }
        _ => false,
    }
}

/// The index of `there` that the server would not have beside a new one. It has two of the same
/// keys when their conditions differ, or only one of them is unique.
pub(crate) fn clash(new: &IndexCommand, there: &[DocumentIndex]) -> Option<IndexClash> {
    let asked = catalog::index(&new.definition.0).ok()?;
    let has_text = |index: &DocumentIndex| index.keys.iter().any(|key| is(key, TEXT));
    let keys = in_one_order(&asked.keys);
    let same_keys = there.iter().find(|other| {
        let same = in_one_order(&other.keys) == keys
            && other.unique == asked.unique
            && part(other, FILTER) == part(&asked, FILTER)
            && !other.sparse
            && part(other, "collation").is_none();
        same || (other.name == OF_THE_ID && other.keys == asked.keys)
    });
    if let Some(other) = same_keys {
        return Some(IndexClash::SameKeys(other.name.clone()));
    }
    if has_text(&asked)
        && let Some(other) = there.iter().find(|other| has_text(other))
    {
        return Some(IndexClash::OnlyOne {
            name: other.name.clone(),
            kind: TEXT.to_owned(),
        });
    }
    let same_name = there.iter().any(|other| other.name == new.name);
    same_name.then(|| IndexClash::SameName(new.name.clone()))
}

/// The server keeps the text keys of an index by their names, whatever the order they came in.
fn in_one_order(keys: &[IndexKey]) -> Vec<&IndexKey> {
    let mut keys: Vec<_> = keys.iter().collect();
    for texts in keys.chunk_by_mut(|a, b| is(a, TEXT) && is(b, TEXT)) {
        texts.sort_by(|a, b| a.path.cmp(&b.path));
    }
    keys
}

fn part<'a>(index: &'a DocumentIndex, key: &str) -> Option<&'a [u8]> {
    let index = RawDocument::from_bytes(&index.raw.0).ok()?;
    Some(index.get_document(key).ok()?.as_bytes())
}

pub(crate) fn drop(collection: &str, index: &DocumentIndex) -> Result<IndexDrop, String> {
    let name = &index.name;
    if name == OF_THE_ID {
        return Err("The _id_ index can't be dropped.".into());
    }
    may_name(name)?;
    let mut text = named(collection);
    text.push_str(".dropIndex(");
    push_text(&mut text, name);
    text.push(')');
    Ok(IndexDrop {
        name: name.clone(),
        text,
        again: self::text(collection, &index.raw, ""),
    })
}

/// The name of one index, and never of all of them.
pub(crate) struct OneIndex<'a>(&'a str);

impl<'a> OneIndex<'a> {
    pub fn named(name: &'a str) -> Result<Self, String> {
        match name {
            "" => Err("An index without a name can't be dropped.".into()),
            name => may_name(name).map(|()| Self(name)),
        }
    }

    pub fn name(&self) -> &'a str {
        self.0
    }
}

/// The filter of the documents that the server deletes by `definition` as soon as it can, when its
/// clock says `now`: `None` when it deletes none.
pub(crate) fn expired(definition: &DocumentBytes, now: DateTime) -> Option<RawDocumentBuf> {
    let definition = RawDocument::from_bytes(&definition.0).ok()?;
    let after = number(definition, EXPIRY)?.checked_mul(1_000)?;
    let keys = definition.get_document("key").ok()?;
    let (key, _) = keys.iter().next()?.ok()?;
    let before = DateTime::from_millis(now.timestamp_millis().saturating_sub(after));
    // Only a date is less than a date: a text, a number or nothing is never deleted.
    let mut old = RawDocumentBuf::new();
    old.append(key, rawdoc! { "$lt": before });
    Some(match definition.get_document(FILTER) {
        Ok(filter) => rawdoc! { "$and": [old, filter.to_owned()] },
        Err(_) => old,
    })
}

/// The indexes that `running`, the commands under way, make. Newer servers have two commands for
/// one index: that of the user, and one of their own that says how far it is.
pub(crate) fn building(running: &DocumentBatch) -> Result<Vec<IndexBuilding>> {
    let mut all: Vec<IndexBuilding> = Vec::new();
    for command in running.iter() {
        let strange = |_| unreadable("a command under way that breaks off");
        let running = RawDocument::from_bytes(command).map_err(strange)?;
        let micros = number(running, "microsecs_running").unwrap_or(0);
        let time = Duration::from_micros(micros.try_into().unwrap_or(0));
        let percent = percent(running);
        let made = running.get_document("command");
        let made = made.and_then(|command| command.get_array("indexes")).ok();
        for index in made.into_iter().flatten().flatten() {
            let name = index.as_document().and_then(|it| it.get_str("name").ok());
            let Some(name) = name else { continue };
            match all.iter_mut().find(|it| it.name == name) {
                Some(known) => {
                    known.running = known.running.max(time);
                    // Of several servers, the one that is last.
                    known.percent = match (known.percent, percent) {
                        (Some(one), Some(other)) => Some(one.min(other)),
                        (one, other) => one.or(other),
                    };
                }
                None => all.push(IndexBuilding {
                    name: name.to_owned(),
                    percent,
                    running: time,
                }),
            }
        }
    }
    Ok(all)
}

/// The server counts from 0 twice: while it reads the documents, and while it writes the index.
/// Each of these is one half here. 100 is for an index that is ready.
fn percent(running: &RawDocument) -> Option<u8> {
    let half = match running.get_str("msg").ok()? {
        it if it.contains("scanning collection") => 0,
        it if it.contains("inserting keys") => 50,
        _ => return None,
    };
    let progress = running.get_document("progress").ok()?;
    let done = number(progress, "done")?;
    let total = number(progress, "total").filter(|total| *total > 0)?;
    let part = done.clamp(0, total) * 50 / total;
    u8::try_from(half + part)
        .ok()
        .map(|percent| percent.min(99))
}

pub(crate) fn refused(refusal: &Refusal) -> IndexRefusal {
    if let Some(values) = &refusal.duplicate {
        return duplicate(values);
    }
    match refusal.code {
        Refusal::OTHER_COLLECTION | Refusal::NAMESPACE_NOT_FOUND => IndexRefusal::Replaced,
        Refusal::UNAUTHORIZED => IndexRefusal::NotAllowed,
        Refusal::INDEX_NOT_FOUND => IndexRefusal::NotThere,
        Refusal::INDEX_BUILD_ABORTED if refusal.mentions("dropIndexes command") => {
            IndexRefusal::Stopped
        }
        Refusal::INDEX_BUILD_ABORTED if refusal.mentions("drop") => IndexRefusal::Replaced,
        _ => IndexRefusal::Other(reason(refusal.message())),
    }
}

fn duplicate(values: &RawDocument) -> IndexRefusal {
    let mut said = Vec::new();
    for element in values.iter_elements().flatten() {
        let key = element.key().as_str();
        let mut one = format!("{key}: {}", told(&element));
        if element.element_type() == ElementType::Null {
            one.push_str(&format!(" or no {key}"));
        }
        said.push(one);
    }
    let mut filter = String::new();
    push_document(&mut filter, values.as_bytes());
    IndexRefusal::Duplicate {
        values: said.join(", "),
        filter,
    }
}

/// The last of the causes that the server puts one behind the other: those before it are about its
/// own work. The definition that may come after it is known to the user.
pub(crate) fn reason(message: &str) -> String {
    let last = message.rsplit(" :: caused by :: ").next();
    let mut said = last.unwrap_or(message);
    for repeated in [" Index spec:", " Requested index:"] {
        said = said.split(repeated).next().unwrap_or(said);
    }
    let words: Vec<&str> = said.split_whitespace().collect();
    let mut said = words.join(" ");
    if let Some((at, _)) = said.char_indices().nth(ACCOUNT) {
        said.truncate(at);
        said.push_str(CUT_OFF);
    }
    said.trim_start_matches("Error: ")
        .trim_end_matches('.')
        .to_owned()
}

#[cfg(test)]
mod tests {
    use bson::{Document, doc};

    use super::*;

    fn key(path: &str, order: &str) -> IndexKey {
        IndexKey {
            path: path.into(),
            order: match order {
                "1" => KeyOrder::Ascending,
                "-1" => KeyOrder::Descending,
                kind => KeyOrder::Special(kind.into()),
            },
        }
    }

    fn new(keys: &[(&str, &str)]) -> NewDocumentIndex {
        NewDocumentIndex {
            keys: keys.iter().map(|(path, order)| key(path, order)).collect(),
            ..NewDocumentIndex::default()
        }
    }

    fn bytes(document: &Document) -> DocumentBytes {
        DocumentBytes(document.to_vec().unwrap())
    }

    fn there(definition: Document) -> DocumentIndex {
        catalog::index(&bytes(&definition).0).unwrap()
    }

    fn sent(command: &IndexCommand) -> Document {
        Document::from_reader(command.definition.0.as_slice()).unwrap()
    }

    fn made(index: &NewDocumentIndex) -> IndexCommand {
        command("orders", index).unwrap_or_else(|problem| panic!("{problem}"))
    }

    fn wrong(index: &NewDocumentIndex) -> (IndexPart, String) {
        let problem = command("orders", index).unwrap_err();
        (problem.part, problem.said)
    }

    #[test]
    fn a_command_says_what_is_sent() {
        let open = NewDocumentIndex {
            filter: Some(bytes(&doc! { "status": "open" })),
            ..new(&[("status", "1"), ("placed_at", "-1")])
        };
        let command = made(&open);
        assert_eq!(command.name, "status_1_placed_at_-1");
        assert!(!command.expires);
        assert_eq!(
            sent(&command),
            doc! {
                "key": { "status": 1, "placed_at": -1 }, "name": "status_1_placed_at_-1",
                "partialFilterExpression": { "status": "open" },
            }
        );
        assert_eq!(
            command.text,
            "db.orders.createIndex(\n  {status: 1, placed_at: -1},\n  \
             {name: 'status_1_placed_at_-1', partialFilterExpression: {status: 'open'}})"
        );
        let old = NewDocumentIndex {
            name: "old ones".into(),
            unique: true,
            expires_after_seconds: Some(63_072_000),
            ..new(&[("since", "1")])
        };
        let old = made(&old);
        assert!(old.expires);
        assert_eq!(
            sent(&old),
            doc! {
                "key": { "since": 1 }, "name": "old ones", "unique": true,
                "expireAfterSeconds": 63_072_000,
            }
        );
        assert_eq!(
            old.text,
            "db.orders.createIndex(\n  {since: 1},\n  \
             {name: 'old ones', unique: true, expireAfterSeconds: 63072000})"
        );
        let mixed = made(&new(&[("a.b", "2dsphere"), ("n", "1")]));
        assert_eq!(mixed.name, "a.b_2dsphere_n_1");
        assert_eq!(
            sent(&mixed).get_document("key").unwrap(),
            &doc! { "a.b": "2dsphere", "n": 1 }
        );
    }

    #[test]
    fn what_the_server_would_refuse_is_refused_at_its_part() {
        let keys = |keys: &[(&str, &str)]| wrong(&new(keys));
        assert_eq!(keys(&[]).0, IndexPart::Keys);
        let key = |at, said: &str| (IndexPart::Key(at), said.to_owned());
        assert_eq!(keys(&[("a", "1"), ("", "1")]), key(1, "Name this key."));
        for path in ["a..b", "a.", ".a"] {
            let said = format!("{path} has a dot without a name beside it.");
            assert_eq!(keys(&[(path, "1")]), key(0, &said));
        }
        for path in ["$x", "a.$x"] {
            let said = "$x is no key: the name of a key can't start with $ here.";
            assert_eq!(keys(&[(path, "1")]), key(0, said));
        }
        made(&new(&[("customer.$id", "1")]));
        for path in ["$**", "address.$**"] {
            let (part, said) = keys(&[(path, "1")]);
            assert_eq!(part, IndexPart::Key(0));
            assert!(said.contains("all the memory of the server"), "{said}");
        }
        assert_eq!(keys(&[("a\0b", "1")]).0, IndexPart::Key(0));
        assert_eq!(
            keys(&[("a", "1"), ("b", "1"), ("a", "-1")]),
            key(2, "a is in this index already.")
        );
        assert_eq!(keys(&[("_id", "-1")]).0, IndexPart::Key(0));
        made(&new(&[("_id", "hashed")]));
        made(&new(&[("_id", "-1"), ("a", "1")]));
        assert_eq!(
            keys(&[("a", "2d")]),
            key(0, "querydo makes no index of the kind 2d.")
        );
        assert_eq!(
            keys(&[("a", "hashed"), ("b", "hashed")]),
            key(1, "Only one key of an index can be hashed.")
        );
        assert_eq!(
            keys(&[("a", "2dsphere"), ("n", "1"), ("b", "text")]),
            key(2, "One index can't have both 2dsphere and text.")
        );
        assert_eq!(
            keys(&[("a", "text"), ("n", "1"), ("b", "text")]),
            key(2, "The text keys of an index stand one after another.")
        );
        made(&new(&[
            ("n", "1"),
            ("a", "text"),
            ("b", "text"),
            ("c", "text"),
        ]));

        let named = |name: &str| {
            wrong(&NewDocumentIndex {
                name: name.into(),
                ..new(&[("a", "1")])
            })
        };
        for name in ["*", "_id_", "a\0"] {
            assert_eq!(named(name).0, IndexPart::Name, "{name:?}");
        }
        let hashed = NewDocumentIndex {
            unique: true,
            ..new(&[("a", "hashed")])
        };
        assert_eq!(wrong(&hashed).0, IndexPart::Unique);
    }

    #[test]
    fn only_a_key_with_dates_can_delete_documents() {
        let after = |keys: &[(&str, &str)], after| {
            let index = NewDocumentIndex {
                expires_after_seconds: Some(after),
                ..new(keys)
            };
            command("orders", &index).map(|command| sent(&command))
        };
        for time in [0, 2_147_483_647] {
            let sent = after(&[("since", "-1")], time).unwrap();
            assert_eq!(sent.get_i32(EXPIRY).unwrap(), time as i32);
        }
        for (keys, time) in [
            (&[("since", "1")][..], 2_147_483_648),
            (&[("since", "1"), ("a", "1")], 10),
            (&[("since", "hashed")], 10),
            (&[("since", "text")], 10),
            (&[("_id", "1")], 10),
        ] {
            assert_eq!(after(keys, time).unwrap_err().part, IndexPart::Expiry);
        }
    }

    #[test]
    fn a_condition_has_only_what_the_server_takes() {
        let read = |filter: Document| {
            let index = NewDocumentIndex {
                filter: Some(bytes(&filter)),
                ..new(&[("a", "1")])
            };
            command("orders", &index).map(|_| ()).map_err(|problem| {
                assert_eq!(problem.part, IndexPart::Filter);
                problem.said
            })
        };
        for taken in [
            doc! { "a": 1, "b.c": "x", "d": { "e": 1 } },
            doc! { "a": { "$gt": 1, "$lte": 9 }, "b": { "$in": [1, 2] } },
            doc! { "a": { "$exists": true }, "b": { "$type": "string" } },
            doc! { "$or": [{ "a": 1 }, { "$and": [{ "b": { "$eq": 2 } }] }] },
            doc! { "customer": { "$ref": "customers", "$id": 1 } },
        ] {
            assert_eq!(read(taken.clone()), Ok(()), "{taken}");
        }
        for (refused, names) in [
            (doc! { "a": { "$ne": 1 } }, "$ne."),
            (doc! { "a": { "$exists": false } }, "$exists: false."),
            (doc! { "a": { "$gt": 1, "$not": { "$gt": 5 } } }, "$not."),
            (doc! { "$nor": [{ "a": 1 }] }, "$nor."),
            (doc! { "$expr": { "$gt": ["$a", 1] } }, "$expr."),
            (
                doc! { "$or": [{ "a": 1 }, { "b": { "$regex": "x" } }] },
                "$regex.",
            ),
            (
                doc! { "a": bson::Regex { pattern: bson::cstr!("x").into(), options: bson::cstr!("").into() } },
                "a pattern.",
            ),
        ] {
            let said = read(refused.clone()).unwrap_err();
            let start = format!("The condition of an index can't have {names}");
            assert!(said.starts_with(&start), "{refused}: {said}");
        }
    }

    #[test]
    fn an_index_in_the_way_is_named() {
        let all = [
            there(doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" }),
            there(doc! { "v": 2, "key": { "placed_at": 1.0 }, "name": "by day" }),
            there(doc! { "v": 2, "key": { "number": 1 }, "name": "number_1", "unique": true }),
            there(doc! {
                "v": 2, "key": { "a": 1 }, "name": "a_open",
                "partialFilterExpression": { "status": "open" },
            }),
            there(doc! { "v": 2, "key": { "b": 1 }, "name": "b_1", "sparse": true }),
            there(doc! {
                "v": 2, "key": { "c": 1 }, "name": "c_vi", "collation": { "locale": "vi" },
            }),
            there(doc! {
                "v": 2, "key": { "_fts": "text", "_ftsx": 1 }, "name": "words",
                "weights": { "note": 1, "title": 1 },
            }),
        ];
        let clash = |index: &NewDocumentIndex| clash(&made(index), &all);
        let same = |name: &str| Some(IndexClash::SameKeys(name.into()));
        assert_eq!(clash(&new(&[("_id", "1")])), same("_id_"));
        assert_eq!(clash(&new(&[("placed_at", "1")])), same("by day"));
        assert_eq!(clash(&new(&[("placed_at", "-1")])), None);
        // The server has these beside one another.
        assert_eq!(
            clash(&NewDocumentIndex {
                name: "plain".into(),
                ..new(&[("number", "1")])
            }),
            None
        );
        assert_eq!(clash(&new(&[("a", "1")])), None);
        assert_eq!(clash(&new(&[("c", "1")])), None);
        assert_eq!(
            clash(&new(&[("b", "1")])),
            Some(IndexClash::SameName("b_1".into()))
        );
        let open = NewDocumentIndex {
            filter: Some(bytes(&doc! { "status": "open" })),
            ..new(&[("a", "1")])
        };
        assert_eq!(clash(&open), same("a_open"));
        let words = new(&[("title", "text"), ("note", "text")]);
        assert_eq!(clash(&words), same("words"));
        assert_eq!(
            clash(&new(&[("body", "text")])),
            Some(IndexClash::OnlyOne {
                name: "words".into(),
                kind: "text".into()
            })
        );
    }

    #[test]
    fn a_dropped_index_can_be_typed_again() {
        let again = |definition: Document| {
            let drop = drop("daily-orders", &there(definition)).unwrap();
            drop.again
                .strip_prefix("db.getCollection('daily-orders').createIndex(")
                .unwrap()
                .to_owned()
        };
        let plain = there(doc! { "v": 2, "key": { "customer_id": 1 }, "name": "customer_id_1" });
        let dropped = drop("orders", &plain).unwrap();
        assert_eq!(dropped.text, "db.orders.dropIndex('customer_id_1')");
        assert_eq!(
            dropped.again,
            "db.orders.createIndex({customer_id: 1}, {name: 'customer_id_1'})"
        );
        assert_eq!(
            again(doc! {
                "v": 2, "key": { "a.b": -1.0, "n": "hashed" }, "name": "it's", "ns": "shop.orders",
                "unique": true, "sparse": true, "hidden": true, "expireAfterSeconds": 5,
                "partialFilterExpression": { "a": { "$gt": 1 } }, "collation": { "locale": "vi" },
            }),
            "{'a.b': -1, n: 'hashed'}, {name: 'it\\'s', unique: true, sparse: true, hidden: true, \
             expireAfterSeconds: 5, partialFilterExpression: {a: {$gt: 1}}, \
             collation: {locale: 'vi'}})"
        );
        let words = |weights: Document, language: &str| {
            again(doc! {
                "v": 2, "key": { "n": 1, "_fts": "text", "_ftsx": 1, "z": -1 }, "name": "words",
                "weights": weights, "default_language": language, "language_override": "language",
                "textIndexVersion": 3,
            })
        };
        assert_eq!(
            words(doc! { "body": 1, "title": 1 }, "english"),
            "{n: 1, body: 'text', title: 'text', z: -1}, {name: 'words'})"
        );
        assert_eq!(
            words(doc! { "body": 1, "title": 10 }, "none"),
            "{n: 1, body: 'text', title: 'text', z: -1}, \
             {name: 'words', weights: {body: 1, title: 10}, default_language: 'none'})"
        );
    }

    #[test]
    fn never_every_index_and_never_that_of_the_ids() {
        for name in ["*", "_id_", "", "a\0b"] {
            assert!(OneIndex::named(name).is_err(), "{name:?}");
            let index = there(doc! { "key": { "a": 1 }, "name": name });
            assert!(
                name.is_empty() || drop("orders", &index).is_err(),
                "{name:?}"
            );
        }
        let of_the_id = there(doc! { "key": { "_id": 1 }, "name": "_id_" });
        assert_eq!(
            drop("orders", &of_the_id).unwrap_err(),
            "The _id_ index can't be dropped."
        );
        for name in ["**", "a*", "*a", "_id_1", "$**_1"] {
            assert_eq!(OneIndex::named(name).ok().map(|it| it.name()), Some(name));
        }
    }

    #[test]
    fn the_documents_to_be_deleted_are_older_than_the_time() {
        let now = DateTime::from_millis(1_000_000_000);
        let index = |filter: Option<Document>| NewDocumentIndex {
            filter: filter.as_ref().map(bytes),
            expires_after_seconds: Some(1_000),
            ..new(&[("log.at", "1")])
        };
        let found = |index: &NewDocumentIndex| {
            let filter = expired(&made(index).definition, now)?;
            Some(Document::try_from(filter).unwrap())
        };
        let old = doc! { "log.at": { "$lt": DateTime::from_millis(999_000_000) } };
        assert_eq!(found(&index(None)), Some(old.clone()));
        let open = doc! { "status": "open" };
        assert_eq!(
            found(&index(Some(open.clone()))),
            Some(doc! { "$and": [old, open] })
        );
        assert_eq!(found(&new(&[("log.at", "1")])), None);
    }

    fn under_way(commands: &[Document]) -> Vec<(String, Option<u8>, u128)> {
        let mut bytes = Vec::new();
        let mut at = Vec::new();
        for command in commands {
            let start = bytes.len() as u32;
            bytes.extend(command.to_vec().unwrap());
            at.push(start..bytes.len() as u32);
        }
        let all = building(&DocumentBatch::new(bytes, at).unwrap()).unwrap();
        all.into_iter()
            .map(|it| (it.name, it.percent, it.running.as_millis()))
            .collect()
    }

    #[test]
    fn an_index_being_made_is_told_once() {
        let of = |name: &str| doc! { "indexes": [{ "name": name }] };
        let user = doc! { "command": of("a_1"), "microsecs_running": 9_000_i64 };
        assert_eq!(
            under_way(std::slice::from_ref(&user)),
            [("a_1".into(), None, 9)]
        );
        let own = |msg: &str, done: i32| {
            doc! {
                "command": of("a_1"), "microsecs_running": 8_000_i64, "msg": msg,
                "progress": { "done": done, "total": 1_000 },
            }
        };
        let reads =
            "Index Build: scanning collection Index Build: scanning collection: 420/1000 42%";
        let writes = "Index Build: inserting keys from external sorter into index";
        for (msg, done, percent) in [
            (reads, 420, Some(21)),
            (reads, 1_000, Some(50)),
            (writes, 420, Some(71)),
            (writes, 1_000, Some(99)),
            (writes, 2_000, Some(99)),
            (
                "Index Build: draining writes received during build",
                10,
                None,
            ),
        ] {
            let both = under_way(&[user.clone(), own(msg, done)]);
            assert_eq!(both, [("a_1".into(), percent, 9)], "{msg}");
        }
        let shards = under_way(&[own(reads, 900), own(reads, 100)]);
        assert_eq!(shards[0].1, Some(5));
        let two = doc! { "command": { "indexes": [{ "name": "a" }, { "name": "b" }] } };
        assert_eq!(under_way(&[two, doc! {}]).len(), 2);
    }

    fn refusal(answer: Document) -> IndexRefusal {
        let answer = bson::RawDocumentBuf::try_from(&answer).unwrap();
        refused(&Refusal::of(&answer).unwrap())
    }

    #[test]
    fn a_refusal_names_its_last_cause() {
        let own = "Index build failed: 1a66: Collection shop.orders ( 6ad8 ) :: caused by :: ";
        let said = |code: i32, message: String| {
            refusal(doc! { "ok": 0.0, "code": code, "errmsg": message })
        };
        let other = |said: &str| IndexRefusal::Other(said.into());
        assert_eq!(
            said(
                510,
                format!(
                    "{own}collection scan stopped. totalRecords: 0; phase: collection scan :: \
                     caused by :: Could not extract geo keys at path 'x'"
                )
            ),
            other("Could not extract geo keys at path 'x'")
        );
        assert_eq!(
            said(
                16766,
                format!("{own}Error: hashed indexes do not currently support array values.")
            ),
            other("hashed indexes do not currently support array values")
        );
        assert_eq!(
            said(67, "Error in specification { key: { n: 1 } } :: caused by :: Expression not supported in partial index: x regex /a/\n".into()),
            other("Expression not supported in partial index: x regex /a/")
        );
        assert_eq!(
            said(85, "An equivalent index already exists with a different name. Requested index: { v: 2 }, existing index: { v: 2 }".into()),
            other("An equivalent index already exists with a different name")
        );
        let long = said(1, "x".repeat(400));
        assert_eq!(long, other(&format!("{}…", "x".repeat(300))));
        assert_eq!(
            said(276, format!("{own}dropIndexes command")),
            IndexRefusal::Stopped
        );
        assert_eq!(
            said(
                276,
                format!("{own}Collection shop.orders(6ad8) is being dropped.")
            ),
            IndexRefusal::Replaced
        );
        for (code, wanted) in [
            (13, IndexRefusal::NotAllowed),
            (26, IndexRefusal::Replaced),
            (27, IndexRefusal::NotThere),
            (361, IndexRefusal::Replaced),
        ] {
            assert_eq!(said(code, "no".into()), wanted);
        }
    }

    #[test]
    fn values_that_are_there_twice_can_be_looked_for() {
        let twice = |values: Document| match refusal(
            doc! { "ok": 0.0, "code": 11000, "errmsg": "E11000", "keyValue": values },
        ) {
            IndexRefusal::Duplicate { values, filter } => (values, filter),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            twice(doc! { "number": 17 }),
            ("number: 17".into(), "{number: 17}".into())
        );
        assert_eq!(
            twice(doc! { "a.b": "it's", "m": null }),
            (
                "a.b: 'it\\'s', m: null or no m".into(),
                "{'a.b': 'it\\'s', m: null}".into()
            )
        );
    }
}
