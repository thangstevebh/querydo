//! Changes of a document as the command that saves them, and as another reading of the document
//! shows them. What is there is compared byte by byte: to the server `5` equals `5.0`, `null` a key
//! that is missing, and `'paid'` an array with `'paid'` in it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bson::raw::RawElement;
use bson::spec::ElementType;
use bson::{RawArray, RawBsonRef, RawDocument};
use qd_core::{
    ChangedKey, DocumentBatch, DocumentBytes, DocumentChange, DocumentInsert, DocumentStep,
    DocumentUpdate, DocumentValue, EditedText, NewDocument, NoDocumentEdit, steps_name,
};

use crate::kinds;
use crate::notation::typed::{push_element, push_entries, push_key, push_text};
use crate::raw::{Raw, Slice};
use crate::value::{CUT_OFF, kind};

pub(crate) const ID: &str = "_id";
/// A value over this many bytes is in the condition by its kind only: the command could get larger
/// than the server takes, and the preview longer than anyone reads. It is still compared.
const MOST_COMPARED: usize = 64 * 1024;
/// The most characters of a value in a message.
const TOLD: usize = 60;
/// Enough values to know which kind is the usual one.
const ENOUGH: usize = 10_000;
/// The most bytes of a new document that the user reads on one line.
const ONE_LINE: usize = 80;

#[derive(Clone, Copy)]
enum Branch<'a> {
    Object(&'a RawDocument),
    Array(&'a RawArray),
}

impl<'a> Branch<'a> {
    fn root(document: &'a [u8]) -> Option<Self> {
        RawDocument::from_bytes(document).ok().map(Self::Object)
    }

    fn of(element: &RawElement<'a>) -> Option<Self> {
        match element.value().ok()? {
            RawBsonRef::Document(inner) => Some(Self::Object(inner)),
            RawBsonRef::Array(items) => Some(Self::Array(items)),
            _ => None,
        }
    }
}

enum Found<'a> {
    Value(RawElement<'a>),
    /// There is no such key or item, and nothing in the way of one.
    Missing,
    /// What is on the way is of another shape, or cannot be read.
    InTheWay,
}

fn find<'a>(document: &'a [u8], at: &[DocumentStep]) -> Found<'a> {
    let Some((last, before)) = at.split_last() else {
        return Found::InTheWay;
    };
    let Some(mut branch) = Branch::root(document) else {
        return Found::InTheWay;
    };
    for step in before {
        branch = match inside(branch, step) {
            Found::Value(element) => match Branch::of(&element) {
                Some(branch) => branch,
                None => return Found::InTheWay,
            },
            other => return other,
        };
    }
    inside(branch, last)
}

fn inside<'a>(branch: Branch<'a>, step: &DocumentStep) -> Found<'a> {
    match (branch, step) {
        (Branch::Object(object), DocumentStep::Key(key)) => {
            for element in object.iter_elements() {
                match element {
                    Ok(element) if element.key().as_str() == key => return Found::Value(element),
                    Ok(_) => {}
                    Err(_) => return Found::InTheWay,
                }
            }
            Found::Missing
        }
        (Branch::Array(items), DocumentStep::Item(place)) => {
            match items.iter_elements().nth(*place) {
                Some(Ok(element)) => Found::Value(element),
                Some(Err(_)) => Found::InTheWay,
                None => Found::Missing,
            }
        }
        _ => Found::InTheWay,
    }
}

/// The value at `at`, or `None` where there is none and one could be.
fn slice<'a>(document: &'a [u8], at: &[DocumentStep]) -> Result<Option<Slice<'a>>, ()> {
    match find(document, at) {
        Found::Value(element) => Ok(Some(Slice::of(document, &element))),
        Found::Missing => Ok(None),
        Found::InTheWay => Err(()),
    }
}

pub(crate) fn steps(document: &[u8], at: &[usize]) -> Option<Vec<DocumentStep>> {
    let mut branch = Branch::root(document);
    let mut steps = Vec::with_capacity(at.len());
    for place in at {
        let element = match branch? {
            Branch::Object(object) => {
                let element = object.iter_elements().nth(*place)?.ok()?;
                steps.push(DocumentStep::Key(element.key().as_str().to_owned()));
                element
            }
            Branch::Array(items) => {
                steps.push(DocumentStep::Item(*place));
                items.iter_elements().nth(*place)?.ok()?
            }
        };
        branch = Branch::of(&element);
    }
    Some(steps)
}

pub(crate) fn may_edit(
    document: &[u8],
    at: &[DocumentStep],
    new: bool,
) -> Result<(), NoDocumentEdit> {
    let id = [DocumentStep::Key(ID.into())];
    if !new && at.first() == id.first() {
        return Err(NoDocumentEdit::Id);
    }
    if !new && !matches!(find(document, &id), Found::Value(_)) {
        return Err(NoDocumentEdit::NoId);
    }
    may_change(document, at)
}

fn may_change(document: &[u8], at: &[DocumentStep]) -> Result<(), NoDocumentEdit> {
    let mut branch = Branch::root(document);
    for (level, step) in at.iter().enumerate() {
        if let DocumentStep::Key(key) = step
            && (key.is_empty() || key.starts_with('$') || key.contains(['.', '\0']))
        {
            return Err(NoDocumentEdit::KeyName(key.clone()));
        }
        // Past a key that is missing there is nothing to be in the way, and no array either.
        let Some(here) = branch else {
            match step {
                DocumentStep::Key(_) => continue,
                DocumentStep::Item(_) => {
                    return Err(NoDocumentEdit::Nowhere(steps_name(&at[..=level])));
                }
            }
        };
        if let Branch::Object(object) = here {
            let mut keys = HashSet::new();
            for element in object.iter_elements() {
                let element = element.map_err(|_| NoDocumentEdit::Unreadable)?;
                let key = element.key().as_str();
                if !keys.insert(key) {
                    return Err(NoDocumentEdit::TwoKeys(key.to_owned()));
                }
            }
        }
        branch = match inside(here, step) {
            Found::Value(element) if level + 1 < at.len() => {
                let next = Branch::of(&element);
                if next.is_none() {
                    return Err(NoDocumentEdit::NoObject {
                        key: steps_name(&at[..=level]),
                        kind: kind(&element),
                    });
                }
                next
            }
            Found::Value(_) => None,
            Found::Missing if matches!(step, DocumentStep::Item(_)) => {
                return Err(NoDocumentEdit::Nowhere(steps_name(&at[..=level])));
            }
            Found::Missing => None,
            Found::InTheWay => {
                return Err(match step {
                    DocumentStep::Key(_) => NoDocumentEdit::FromArray(steps_name(at)),
                    DocumentStep::Item(_) => NoDocumentEdit::Nowhere(steps_name(at)),
                });
            }
        };
    }
    Ok(())
}

pub(crate) fn edited_text(document: &[u8], at: &[DocumentStep]) -> Option<EditedText> {
    match find(document, at) {
        Found::Value(element) => Some(kinds::edited(&element)),
        _ => None,
    }
}

pub(crate) fn usual_kind(read: &[Arc<DocumentBatch>], path: &[String]) -> Option<&'static str> {
    let at: Vec<_> = path.iter().cloned().map(DocumentStep::Key).collect();
    let mut kinds: Vec<(&'static str, usize)> = Vec::new();
    let documents = read.iter().flat_map(|batch| batch.iter());
    let values = documents.filter_map(|document| match find(document, &at) {
        Found::Value(element) => Some(kind(&element)).filter(|kind| *kind != "null"),
        _ => None,
    });
    for kind in values.take(ENOUGH) {
        match kinds.iter_mut().find(|(met, _)| *met == kind) {
            Some((_, times)) => *times += 1,
            None => kinds.push((kind, 1)),
        }
    }
    let most = kinds.iter().map(|(_, times)| *times).max()?;
    let first = kinds.into_iter().find(|(_, times)| *times == most);
    first.map(|(kind, _)| kind)
}

pub(crate) fn id(document: &[u8]) -> Option<DocumentValue> {
    let id = slice(document, &[DocumentStep::Key(ID.into())]).ok()??;
    Some(id.into_value())
}

pub(crate) fn update(
    collection: &str,
    document: &[u8],
    changes: &[DocumentChange],
) -> Result<Option<DocumentUpdate>, NoDocumentEdit> {
    let mut filter = Raw::default();
    let (mut set, mut unset) = (Raw::default(), Raw::default());
    let mut edited: Vec<&[DocumentStep]> = Vec::new();
    for DocumentChange { at, to } in changes {
        may_edit(document, at, false)?;
        let old = find(document, at);
        if to.is_none() && matches!(at.last(), Some(DocumentStep::Item(_))) {
            return Err(NoDocumentEdit::Item);
        }
        let new = match to {
            Some(value) => Some(Slice::only(value).ok_or(NoDocumentEdit::Unreadable)?),
            None => None,
        };
        let was = match &old {
            Found::Value(element) => Some(Slice::of(document, element)),
            _ => None,
        };
        if new == was {
            continue;
        }
        once(&mut edited, at)?;
        let path = steps_name(at);
        if filter.is_empty() {
            let id = slice(document, &[DocumentStep::Key(ID.into())]);
            filter.put(ID, id.ok().flatten().ok_or(NoDocumentEdit::NoId)?);
        }
        match &old {
            Found::Value(element) => condition(&mut filter, &path, element, document),
            _ => {
                let mut missing = Raw::default();
                missing.put_bool("$exists", false);
                filter.put_document(&path, &missing.finish());
            }
        }
        match new {
            Some(new) => set.put(&path, new),
            None => unset.put_text(&path, ""),
        }
    }
    if edited.is_empty() {
        return Ok(None);
    }
    let mut update = Raw::default();
    for (operator, keys) in [("$set", set), ("$unset", unset)] {
        if !keys.is_empty() {
            update.put_document(operator, &keys.finish());
        }
    }
    let (filter, update) = (filter.finish(), update.finish());
    let mut text = named(collection);
    text.push_str(".updateOne(\n  ");
    push_document(&mut text, &filter);
    text.push_str(",\n  ");
    push_document(&mut text, &update);
    text.push(')');
    Ok(Some(DocumentUpdate {
        filter: DocumentBytes(filter),
        update: DocumentBytes(update),
        text,
    }))
}

fn once<'a>(
    edited: &mut Vec<&'a [DocumentStep]>,
    at: &'a [DocumentStep],
) -> Result<(), NoDocumentEdit> {
    let same = |it: &&&[DocumentStep]| at.starts_with(it) || it.starts_with(at);
    if let Some(other) = edited.iter().find(same) {
        let whole = if other.len() < at.len() { other } else { at };
        return Err(NoDocumentEdit::Twice(steps_name(whole)));
    }
    edited.push(at);
    Ok(())
}

pub(crate) fn insert(
    collection: &str,
    new: &NewDocument,
) -> Result<DocumentInsert, NoDocumentEdit> {
    let unreadable = NoDocumentEdit::Unreadable;
    let mut start = Raw::default();
    start.put(ID, Slice::only(&new.id).ok_or(unreadable.clone())?);
    if let Some(DocumentBytes(from)) = &new.from {
        let document = RawDocument::from_bytes(from).map_err(|_| unreadable.clone())?;
        for element in document.iter_elements() {
            let element = element.map_err(|_| unreadable.clone())?;
            let key = element.key().as_str();
            if key != ID {
                start.put(key, Slice::of(from, &element));
            }
        }
    }
    let start = start.finish();
    let mut changes = possible(&start, &new.changes)?;
    // Without an id of its own it keeps the one it was made with.
    changes.retain(|(at, to)| to.is_some() || !matches!(at, [DocumentStep::Key(key)] if key == ID));
    let document = changed(&start, Branch::root(&start), &changes)?;
    let mut text = named(collection);
    text.push_str(".insertOne(");
    let before = text.len();
    push_document(&mut text, &document);
    if text.len() - before > ONE_LINE {
        text.truncate(before);
        push_lines(&mut text, &document);
    }
    text.push(')');
    Ok(DocumentInsert {
        id: id(&document).ok_or(NoDocumentEdit::NoId)?,
        document: DocumentBytes(document),
        text,
    })
}

pub(crate) fn edited(
    document: &[u8],
    changes: &[DocumentChange],
) -> Result<DocumentBytes, NoDocumentEdit> {
    let root = Branch::root(document).ok_or(NoDocumentEdit::Unreadable)?;
    let changes = possible(document, changes)?;
    changed(document, Some(root), &changes).map(DocumentBytes)
}

pub(crate) fn with_change(
    document: &[u8],
    changes: &[DocumentChange],
    change: DocumentChange,
) -> Result<Vec<DocumentChange>, NoDocumentEdit> {
    let now = edited(document, changes)?;
    let now = edited(&now.0, std::slice::from_ref(&change))?;
    let whole = changes.iter().find(|it| change.at.starts_with(&it.at));
    let at = whole.map_or(change.at, |whole| whole.at.clone());
    let place = changes.iter().position(|it| it.at.starts_with(&at));
    let mut made: Vec<_> = changes.to_vec();
    made.retain(|it| !it.at.starts_with(&at));
    let to = slice(&now.0, &at).unwrap_or_default();
    if slice(document, &at) != Ok(to) {
        let to = to.map(Slice::into_value);
        let place = place.unwrap_or(made.len());
        made.insert(place, DocumentChange { at, to });
    }
    Ok(made)
}

pub(crate) fn without_change(
    document: &[u8],
    changes: &[DocumentChange],
    at: &[DocumentStep],
) -> Result<Vec<DocumentChange>, NoDocumentEdit> {
    let was = slice(document, at).ok().flatten();
    let back = DocumentChange {
        at: at.to_vec(),
        to: was.map(Slice::into_value),
    };
    with_change(document, changes, back).or_else(|_| {
        // The object around it is another value now, with no room for it.
        let mut left = changes.to_vec();
        left.retain(|it| !it.at.starts_with(at) && !at.starts_with(&it.at));
        edited(document, &left).map(|_| left)
    })
}

/// A change of a place, with the value it gets.
type Change<'a> = (&'a [DocumentStep], Option<Slice<'a>>);

/// `changes` with their values, when each can be made in `document` and no place is named twice.
fn possible<'a>(
    document: &[u8],
    changes: &'a [DocumentChange],
) -> Result<Vec<Change<'a>>, NoDocumentEdit> {
    let mut edited: Vec<&[DocumentStep]> = Vec::new();
    let mut found = Vec::with_capacity(changes.len());
    for DocumentChange { at, to } in changes {
        may_change(document, at)?;
        once(&mut edited, at)?;
        let to = match to {
            Some(value) => Some(Slice::only(value).ok_or(NoDocumentEdit::Unreadable)?),
            None if matches!(at.last(), Some(DocumentStep::Item(_))) => {
                return Err(NoDocumentEdit::Item);
            }
            None => None,
        };
        found.push((&at[..], to));
    }
    Ok(found)
}

/// `branch`, an object or array of `document`, with `changes` made: new keys come after those there
/// are, in the order of the changes. Each of the changes has been found possible.
fn changed(
    document: &[u8],
    branch: Option<Branch<'_>>,
    changes: &[Change<'_>],
) -> Result<Vec<u8>, NoDocumentEdit> {
    let mut made = Raw::default();
    let mut left: Vec<_> = changes.to_vec();
    let elements: Vec<_> = match branch {
        Some(Branch::Object(object)) => object.iter_elements().collect(),
        Some(Branch::Array(items)) => items.iter_elements().collect(),
        None => Vec::new(),
    };
    let is_array = matches!(branch, Some(Branch::Array(_)));
    for (place, element) in elements.into_iter().enumerate() {
        let element = element.map_err(|_| NoDocumentEdit::Unreadable)?;
        let key = element.key().as_str();
        let here = |step: &DocumentStep| match step {
            DocumentStep::Key(name) => !is_array && name == key,
            DocumentStep::Item(item) => is_array && *item == place,
        };
        let of_it = left.extract_if(.., |(at, _)| at.first().is_some_and(here));
        let of_it: Vec<_> = of_it.collect();
        match &of_it[..] {
            [] => made.put(key, Slice::of(document, &element)),
            [([_], to)] => {
                if let Some(to) = to {
                    made.put(key, *to);
                }
            }
            _ => put_inside(&mut made, key, document, Branch::of(&element), &of_it)?,
        }
    }
    while let Some((at, to)) = left.first().copied() {
        let Some((DocumentStep::Key(key), rest)) = at.split_first() else {
            return Err(NoDocumentEdit::Nowhere(steps_name(at)));
        };
        let of_it: Vec<_> = left
            .extract_if(.., |(other, _)| other.first() == at.first())
            .collect();
        match (rest, to) {
            ([], Some(to)) => made.put(key, to),
            ([], None) => {}
            // A key taken out of an object that was never there does not bring the object.
            _ if of_it.iter().all(|(_, to)| to.is_none()) => {}
            _ => put_inside(&mut made, key, document, None, &of_it)?,
        }
    }
    Ok(made.finish())
}

fn put_inside(
    made: &mut Raw,
    key: &str,
    document: &[u8],
    branch: Option<Branch<'_>>,
    changes: &[Change<'_>],
) -> Result<(), NoDocumentEdit> {
    let inside: Vec<_> = changes.iter().map(|(at, to)| (&at[1..], *to)).collect();
    let is_array = matches!(branch, Some(Branch::Array(_)));
    let inside = changed(document, branch, &inside)?;
    match is_array {
        true => made.put_array(key, &inside),
        false => made.put_document(key, &inside),
    }
    Ok(())
}

pub(crate) fn deletion(collection: &str, id: &DocumentValue) -> String {
    let mut filter = Raw::default();
    if let Some(id) = Slice::only(id) {
        filter.put(ID, id);
    }
    let mut text = named(collection);
    text.push_str(".deleteOne(");
    push_document(&mut text, &filter.finish());
    text.push(')');
    text
}

/// `path` in the filter as it was read, so that the server finds the document only unchanged.
fn condition(filter: &mut Raw, path: &str, was: &RawElement<'_>, document: &[u8]) {
    let slice = Slice::of(document, was);
    let of_kind = |kind: &str| {
        let mut of_kind = Raw::default();
        of_kind.put_text("$type", kind);
        of_kind.finish()
    };
    let is_operator = || {
        let object = was
            .value()
            .ok()?
            .as_document()?
            .iter_elements()
            .next()?
            .ok()?;
        Some(object.key().as_str().starts_with('$'))
    };
    match was.element_type() {
        // `null` alone finds the documents without the key too.
        ElementType::Null => filter.put_document(path, &of_kind("null")),
        ElementType::Undefined => filter.put_document(path, &of_kind("undefined")),
        _ if slice.bytes.len() > MOST_COMPARED => {
            filter.put_document(
                path,
                &of_kind(match kind(was) {
                    "uuid" => "binData",
                    kind => kind,
                }),
            );
        }
        // On its own a pattern looks for texts that fit it.
        ElementType::RegularExpression => {
            let mut equal = Raw::default();
            equal.put("$eq", slice);
            filter.put_document(path, &equal.finish());
        }
        ElementType::EmbeddedDocument if is_operator() == Some(true) => {
            let mut equal = Raw::default();
            equal.put("$eq", slice);
            filter.put_document(path, &equal.finish());
        }
        _ => filter.put(path, slice),
    }
}

pub(crate) fn push_document(out: &mut String, document: &[u8]) {
    if let Ok(document) = RawDocument::from_bytes(document) {
        push_entries(out, document.iter_elements().map(Result::ok), 0);
    }
}

/// One key of `document` a line.
fn push_lines(out: &mut String, document: &[u8]) {
    let Ok(document) = RawDocument::from_bytes(document) else {
        return;
    };
    out.push('{');
    for (at, element) in document.iter_elements().map_while(Result::ok).enumerate() {
        out.push_str(if at > 0 { ",\n  " } else { "\n  " });
        push_key(out, element.key().as_str());
        out.push_str(": ");
        push_element(out, &element, 1);
    }
    out.push_str("\n}");
}

/// What the database object of `mongosh` has by these names is not a collection.
const TAKEN: [&str; 79] = [
    "adminCommand",
    "aggregate",
    "auth",
    "changeUserPassword",
    "checkMetadataConsistency",
    "cloneCollection",
    "cloneDatabase",
    "commandHelp",
    "constructor",
    "copyDatabase",
    "createCollection",
    "createEncryptedCollection",
    "createRole",
    "createUser",
    "createView",
    "currentOp",
    "dropAllRoles",
    "dropAllUsers",
    "dropDatabase",
    "dropRole",
    "dropUser",
    "fsyncLock",
    "fsyncUnlock",
    "getCollection",
    "getCollectionInfos",
    "getCollectionNames",
    "getLastError",
    "getLastErrorObj",
    "getLogComponents",
    "getMongo",
    "getName",
    "getProfilingStatus",
    "getReplicationInfo",
    "getRole",
    "getRoles",
    "getSiblingDB",
    "getUser",
    "getUsers",
    "grantPrivilegesToRole",
    "grantRolesToRole",
    "grantRolesToUser",
    "hasOwnProperty",
    "hello",
    "help",
    "hostInfo",
    "isMaster",
    "isPrototypeOf",
    "killOp",
    "listCommands",
    "logout",
    "printCollectionStats",
    "printReplicationInfo",
    "printSecondaryReplicationInfo",
    "printShardingStatus",
    "printSlaveReplicationInfo",
    "propertyIsEnumerable",
    "revokePrivilegesFromRole",
    "revokeRolesFromRole",
    "revokeRolesFromUser",
    "rotateCertificates",
    "runCommand",
    "serverBits",
    "serverBuildInfo",
    "serverCmdLineOpts",
    "serverStatus",
    "setLogLevel",
    "setProfilingLevel",
    "setSecondaryOk",
    "shutdownServer",
    "sql",
    "stats",
    "toJSON",
    "toLocaleString",
    "toString",
    "updateRole",
    "updateUser",
    "valueOf",
    "version",
    "watch",
];

/// `db.orders`, and `db.getCollection('daily-orders')` where that is no name in JavaScript.
pub(crate) fn named(collection: &str) -> String {
    let plain = collection.starts_with(|c: char| c.is_ascii_alphabetic())
        && collection
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !TAKEN.contains(&collection);
    if plain {
        return format!("db.{collection}");
    }
    let mut out = String::from("db.getCollection(");
    push_text(&mut out, collection);
    out.push(')');
    out
}

/// The part of a path that another program must have left alone: an item is found by its place,
/// which any change of its array may give to another one.
fn compared(at: &[DocumentStep]) -> &[DocumentStep] {
    let array = at
        .iter()
        .position(|step| matches!(step, DocumentStep::Item(_)));
    &at[..array.unwrap_or(at.len())]
}

pub(crate) fn changed_since(
    read: &[u8],
    now: &[u8],
    changes: &[DocumentChange],
) -> Option<ChangedKey> {
    changes.iter().find_map(|change| {
        let at = compared(&change.at);
        let same = slice(read, at).is_ok_and(|was| slice(now, at) == Ok(was));
        (!same).then(|| ChangedKey {
            name: steps_name(at),
            now: match find(now, at) {
                Found::Value(element) => Some(told(&element)),
                _ => None,
            },
        })
    })
}

pub(crate) fn difference(read: &[u8], now: &[u8]) -> Option<ChangedKey> {
    fn keys(document: &[u8]) -> Vec<(&str, RawElement<'_>)> {
        let elements = RawDocument::from_bytes(document).map(RawDocument::iter_elements);
        let elements = elements.into_iter().flatten().map_while(Result::ok);
        elements
            .map(|element| (element.key().as_str(), element))
            .collect()
    }
    let (was, is) = (keys(read), keys(now));
    let there: HashMap<&str, &RawElement<'_>> = is.iter().map(|(key, it)| (*key, it)).collect();
    let known: HashSet<&str> = was.iter().map(|(key, _)| *key).collect();
    let other = was.iter().find(|(key, was)| {
        let is = there.get(key).map(|it| Slice::of(now, it));
        is != Some(Slice::of(read, was))
    });
    let new = || is.iter().find(|(key, _)| !known.contains(key));
    let (key, _) = other.or_else(new)?;
    Some(ChangedKey {
        name: (*key).to_owned(),
        now: there.get(key).map(|it| told(it)),
    })
}

pub(crate) fn told(element: &RawElement<'_>) -> String {
    let mut text = String::new();
    push_element(&mut text, element, 0);
    if let Some((at, _)) = text.char_indices().nth(TOLD) {
        text.truncate(at);
        text.push_str(CUT_OFF);
    }
    text
}

pub(crate) fn holds(document: &[u8], changes: &[DocumentChange]) -> bool {
    changes.iter().all(|change| {
        let new = change.to.as_ref().map(Slice::only);
        match (slice(document, &change.at), new) {
            (Ok(there), Some(new)) => there.is_some() && there == new,
            (Ok(there), None) => there.is_none(),
            (Err(()), _) => false,
        }
    })
}

#[cfg(test)]
mod tests {
    use bson::{RawDocumentBuf, rawdoc};

    use super::*;
    use crate::notation;
    use crate::raw::value_of;

    /// `items.0.sku`: a number is a place in an array.
    fn at(path: &str) -> Vec<DocumentStep> {
        let step = |step: &str| match step.parse() {
            Ok(place) => DocumentStep::Item(place),
            Err(_) => DocumentStep::Key(step.to_owned()),
        };
        path.split('.').map(step).collect()
    }

    fn change(path: &str, to: Option<&str>) -> DocumentChange {
        let value = |text| value_of(notation::value(text).unwrap().to_bson().as_raw_bson_ref());
        DocumentChange {
            at: at(path),
            to: to.map(value),
        }
    }

    fn order() -> RawDocumentBuf {
        rawdoc! {
            "_id": 7, "status": "paid", "total": 5, "coupon": null, "pattern": bson::Regex {
                pattern: "^a".try_into().unwrap(), options: "i".try_into().unwrap(),
            },
            "address": { "city": "Hue", "geo": { "lat": 1.5 } },
            "items": [{ "sku": "S1", "n": 2 }, { "sku": "S2", "n": 1 }],
            "ref": { "$ref": "customers", "$id": 9 },
        }
    }

    fn refused(changes: &[DocumentChange]) -> NoDocumentEdit {
        update("orders", order().as_bytes(), changes).unwrap_err()
    }

    /// `order` with `changes` typed one after another, in the notation, then what is left of them.
    fn typed(changes: &[(&str, Option<&str>)]) -> (String, Vec<String>) {
        let order = order();
        let made = changes.iter().fold(Vec::new(), |made, (path, to)| {
            with_change(order.as_bytes(), &made, change(path, *to)).unwrap()
        });
        let mut text = String::new();
        push_document(&mut text, &edited(order.as_bytes(), &made).unwrap().0);
        let left = made.iter().map(|it| steps_name(&it.at)).collect();
        (text, left)
    }

    #[test]
    fn edits_of_one_document_stay_apart_or_go_into_one_another() {
        let start = "{_id: 7, status: 'paid', total: 5, coupon: null, pattern: /^a/i, ";
        let end = ", ref: {$ref: 'customers', $id: 9}}";
        let items = "items: [{sku: 'S1', n: 2}, {sku: 'S2', n: 1}]";

        let (text, left) = typed(&[("address.city", Some("'Hanoi'")), ("items.0.n", Some("3"))]);
        assert_eq!(
            text,
            format!(
                "{start}address: {{city: 'Hanoi', geo: {{lat: 1.5}}}}, \
                 items: [{{sku: 'S1', n: 3}}, {{sku: 'S2', n: 1}}]{end}"
            )
        );
        assert_eq!(left, ["address.city", "items.0.n"]);

        // Inside a value changed as a whole: into it, and it stays where it was in the list.
        let (text, left) = typed(&[
            ("address", Some("{city: 'Hanoi'}")),
            ("total", Some("6")),
            ("address.city", Some("'Da Nang'")),
            ("address.district", Some("'Centro'")),
        ]);
        assert!(
            text.contains("address: {city: 'Da Nang', district: 'Centro'}"),
            "{text}"
        );
        assert_eq!(left, ["address", "total"]);

        // The whole after a part of it: the part is gone.
        let (text, left) = typed(&[
            ("address.city", Some("'Hanoi'")),
            ("address.geo.lat", Some("2")),
            ("status", Some("'sent'")),
            ("address", Some("'none'")),
        ]);
        assert!(text.contains("address: 'none', items"), "{text}");
        assert_eq!(left, ["address", "status"]);

        // Back to what was read, byte for byte: nothing is left.
        let (text, left) = typed(&[
            ("address.city", Some("'Hanoi'")),
            ("address", Some("{city: 'Hue', geo: {lat: 1.5}}")),
            ("total", Some("Double(5)")),
            ("total", Some("5")),
            ("coupon", None),
            ("coupon", Some("null")),
            ("gift", Some("true")),
            ("gift", None),
            ("missing", None),
        ]);
        assert_eq!(
            text,
            format!("{start}address: {{city: 'Hue', geo: {{lat: 1.5}}}}, {items}{end}")
        );
        assert!(left.is_empty(), "{left:?}");

        // Another kind is a change, `null` is not a key taken out, and an object made for a key
        // goes with it.
        let (text, left) = typed(&[
            ("total", Some("Double(5)")),
            ("coupon", None),
            ("gift.card", Some("1")),
            ("gift.note", Some("'x'")),
            ("gift.card", None),
        ]);
        assert!(text.contains("total: Double(5), pattern"), "{text}");
        assert!(text.ends_with(", gift: {note: 'x'}}"), "{text}");
        assert_eq!(left, ["total", "coupon", "gift.note"]);
    }

    #[test]
    fn a_change_taken_back_leaves_what_was_read() {
        let order = order();
        let back = |changes: &[(&str, Option<&str>)], path: &str| {
            let made = changes.iter().fold(Vec::new(), |made, (path, to)| {
                with_change(order.as_bytes(), &made, change(path, *to)).unwrap()
            });
            let left = without_change(order.as_bytes(), &made, &at(path)).unwrap();
            let mut text = String::new();
            let document = edited(order.as_bytes(), &left).unwrap();
            let Found::Value(address) = find(&document.0, &at("address")) else {
                panic!("no address");
            };
            push_element(&mut text, &address, 0);
            let left: Vec<String> = left.iter().map(|it| steps_name(&it.at)).collect();
            (text, left)
        };
        let whole = [
            ("status", Some("'sent'")),
            ("address", Some("{city: 'Hanoi', zip: 1}")),
        ];
        // Of a value inside one changed as a whole, only that value.
        let (address, left) = back(&whole, "address.city");
        assert_eq!(address, "{city: 'Hue', zip: 1}");
        assert_eq!(left, ["status", "address"]);
        let (address, left) = back(&whole, "address.zip");
        assert_eq!(address, "{city: 'Hanoi'}");
        assert_eq!(left, ["status", "address"]);
        let (address, left) = back(&whole, "address");
        assert_eq!(address, "{city: 'Hue', geo: {lat: 1.5}}");
        assert_eq!(left, ["status"]);
        // There is no object to put it back into.
        let text = [("status", None), ("address", Some("'none'"))];
        let (address, left) = back(&text, "address.city");
        assert_eq!(address, "{city: 'Hue', geo: {lat: 1.5}}");
        assert_eq!(left, ["status"]);
        let (_, left) = back(&text, "total");
        assert_eq!(left, ["status", "address"]);
    }

    #[test]
    fn an_edit_that_cannot_be_made_leaves_the_others() {
        let order = order();
        let whole = vec![change("address", Some("'none'"))];
        let within = with_change(
            order.as_bytes(),
            &whole,
            change("address.city", Some("'x'")),
        );
        assert_eq!(
            within.unwrap_err().to_string(),
            "address holds a value of type string here, not an object, so it can't have a key."
        );
        let item = with_change(order.as_bytes(), &[], change("items.0", None));
        assert_eq!(item, Err(NoDocumentEdit::Item));
        let past = with_change(order.as_bytes(), &[], change("items.2.n", Some("1")));
        assert_eq!(past, Err(NoDocumentEdit::Nowhere("items.2".into())));
        assert_eq!(edited(b"", &whole), Err(NoDocumentEdit::Unreadable));
    }

    #[test]
    fn a_command_names_the_keys_that_changed_and_what_they_held() {
        let two = [change("status", Some("'refunded'")), change("coupon", None)];
        let made = update("orders", order().as_bytes(), &two).unwrap().unwrap();
        assert_eq!(
            made.text,
            "db.orders.updateOne(\n  {_id: 7, status: 'paid', coupon: {$type: 'null'}},\n  \
             {$set: {status: 'refunded'}, $unset: {coupon: ''}})"
        );
        let filter = rawdoc! { "_id": 7, "status": "paid", "coupon": { "$type": "null" } };
        assert_eq!(made.filter.0, filter.as_bytes());
        let set = rawdoc! { "$set": { "status": "refunded" }, "$unset": { "coupon": "" } };
        assert_eq!(made.update.0, set.as_bytes());

        for (path, to, said) in [
            ("coupon", Some("null"), None),
            ("total", Some("5"), None),
            ("missing", None, None),
            (
                "total",
                Some("Double(5)"),
                Some("{_id: 7, total: 5}, {$set: {total: Double(5)}}"),
            ),
            (
                "note",
                Some("null"),
                Some("{_id: 7, note: {$exists: false}}, {$set: {note: null}}"),
            ),
            (
                "address.city",
                Some("'Milan'"),
                Some("{_id: 7, 'address.city': 'Hue'}, {$set: {'address.city': 'Milan'}}"),
            ),
            (
                "billing.city",
                Some("'Milan'"),
                Some(
                    "{_id: 7, 'billing.city': {$exists: false}}, {$set: {'billing.city': 'Milan'}}",
                ),
            ),
            (
                "items.0.n",
                Some("6"),
                Some("{_id: 7, 'items.0.n': 2}, {$set: {'items.0.n': 6}}"),
            ),
            (
                "items.1.sku",
                None,
                Some("{_id: 7, 'items.1.sku': 'S2'}, {$unset: {'items.1.sku': ''}}"),
            ),
            (
                "pattern",
                Some("/b/"),
                Some("{_id: 7, pattern: {$eq: /^a/i}}, {$set: {pattern: /b/}}"),
            ),
            (
                "ref",
                Some("{}"),
                Some("{_id: 7, ref: {$eq: {$ref: 'customers', $id: 9}}}, {$set: {ref: {}}}"),
            ),
        ] {
            let changes = [change(path, to)];
            let made = update("orders", order().as_bytes(), &changes).unwrap();
            let made = made.map(|made| made.text.replace("\n  ", " "));
            let said = said.map(|said| format!("db.orders.updateOne( {said})"));
            assert_eq!(made, said, "{path}");
        }
    }

    /// Another program took the array away; the server would make an object with the key `0`.
    #[test]
    fn an_item_of_an_array_that_is_gone_is_nowhere() {
        for path in ["gone.0", "gone.0.sku", "address.gone.0.sku"] {
            let nowhere = path[..path.find('0').unwrap() + 1].to_owned();
            assert_eq!(
                refused(&[change(path, Some("'x'"))]),
                NoDocumentEdit::Nowhere(nowhere)
            );
        }
    }

    fn new(from: Option<&RawDocumentBuf>, changes: &[(&str, Option<&str>)]) -> NewDocument {
        NewDocument {
            id: value_of(RawBsonRef::Int32(1)),
            from: from.map(|from| DocumentBytes(from.as_bytes().to_vec())),
            changes: changes.iter().map(|(at, to)| change(at, *to)).collect(),
        }
    }

    #[test]
    fn a_new_document_has_its_keys_in_the_order_they_were_typed() {
        for (changes, document, said) in [
            (&[][..], rawdoc! { "_id": 1 }, "{_id: 1}"),
            (
                &[("status", Some("'new'")), ("total", Some("Double(5)"))],
                rawdoc! { "_id": 1, "status": "new", "total": 5.0 },
                "{_id: 1, status: 'new', total: Double(5)}",
            ),
            (
                &[
                    ("address.city", Some("'Hue'")),
                    ("note", Some("null")),
                    ("address.geo.lat", Some("1.5")),
                ],
                rawdoc! {
                    "_id": 1, "address": { "city": "Hue", "geo": { "lat": 1.5 } }, "note": null,
                },
                "{_id: 1, address: {city: 'Hue', geo: {lat: 1.5}}, note: null}",
            ),
            (
                &[("total", Some("5")), ("_id", Some("'A-17'"))],
                rawdoc! { "_id": "A-17", "total": 5 },
                "{_id: 'A-17', total: 5}",
            ),
            // Emptied again: the one it was made with.
            (
                &[("_id", None), ("gone", None), ("other.gone", None)],
                rawdoc! { "_id": 1 },
                "{_id: 1}",
            ),
        ] {
            let made = insert("orders", &new(None, changes)).unwrap();
            assert_eq!(made.document.0, document.as_bytes(), "{said}");
            assert_eq!(made.text, format!("db.orders.insertOne({said})"));
            assert_eq!(Some(made.id), id(document.as_bytes()));
        }
    }

    #[test]
    fn a_duplicate_has_every_key_but_the_id_and_what_was_changed_in_it() {
        let from = order();
        let same = insert("orders", &new(Some(&from), &[])).unwrap();
        let mut wanted = rawdoc! { "_id": 1 };
        for (key, value) in from.iter().flatten().skip(1) {
            wanted.append(key, value);
        }
        assert_eq!(same.document.0, wanted.as_bytes());
        assert_eq!(
            same.text,
            "db.orders.insertOne({\n  _id: 1,\n  status: 'paid',\n  total: 5,\n  coupon: null,\n  \
             pattern: /^a/i,\n  address: {city: 'Hue', geo: {lat: 1.5}},\n  \
             items: [{sku: 'S1', n: 2}, {sku: 'S2', n: 1}],\n  \
             ref: {$ref: 'customers', $id: 9}\n})"
        );

        let changes = [
            ("address.geo.lat", Some("2")),
            ("status", None),
            ("items.1.n", Some("3")),
            ("items.0.sku", None),
            ("address.zip", Some("'49'")),
            ("coupon", Some("{code: 'X'}")),
            ("total", Some("Double(5)")),
        ];
        let made = insert("orders", &new(Some(&from), &changes)).unwrap();
        let wanted = rawdoc! {
            "_id": 1, "total": 5.0, "coupon": { "code": "X" }, "pattern": bson::Regex {
                pattern: "^a".try_into().unwrap(), options: "i".try_into().unwrap(),
            },
            "address": { "city": "Hue", "geo": { "lat": 2 }, "zip": "49" },
            "items": [{ "n": 2 }, { "sku": "S2", "n": 3 }],
            "ref": { "$ref": "customers", "$id": 9 },
        };
        assert_eq!(made.document.0, wanted.as_bytes());

        // Bytes that are no text, twice the same key, and an `_id` that is not the first.
        let mut odd = rawdoc! { "a": "aXX", "_id": 9, "b": 1, "b": 2 }.into_bytes();
        let at = odd.windows(2).position(|two| two == b"XX").unwrap();
        odd[at] = 0xff;
        let odd = NewDocument {
            from: Some(DocumentBytes(odd.clone())),
            ..new(None, &[])
        };
        let made = insert("orders", &odd).unwrap();
        assert!(made.document.0.windows(3).any(|three| three == b"a\xffX"));
        let made = RawDocument::from_bytes(&made.document.0).unwrap();
        let keys = made.iter_elements().map(Result::unwrap);
        let keys: Vec<_> = keys.map(|it| it.key().to_string()).collect();
        assert_eq!(keys, ["_id", "a", "b", "b"]);
    }

    #[test]
    fn what_a_new_document_cannot_have_says_why() {
        use NoDocumentEdit::{FromArray, Item, KeyName, NoObject, Nowhere, Twice, Unreadable};
        let from = order();
        for (changes, reason) in [
            (&[("$set", Some("1"))][..], KeyName("$set".into())),
            (&[("ref.$id", Some("1"))], KeyName("$id".into())),
            (&[("items.sku", Some("1"))], FromArray("items.sku".into())),
            (&[("items.2", Some("1"))], Nowhere("items.2".into())),
            (&[("new.0", Some("1"))], Nowhere("new.0".into())),
            (&[("items.0", None)], Item),
            (
                &[("_id.a", Some("1"))],
                NoObject {
                    key: "_id".into(),
                    kind: "int",
                },
            ),
            (
                &[("address", Some("{}")), ("address.city", None)],
                Twice("address".into()),
            ),
        ] {
            let refused = insert("orders", &new(Some(&from), changes));
            assert_eq!(refused.unwrap_err(), reason, "{changes:?}");
        }
        let broken = NewDocument {
            from: Some(DocumentBytes(vec![9, 9])),
            ..new(None, &[])
        };
        assert_eq!(insert("orders", &broken), Err(Unreadable));
    }

    #[test]
    fn a_deletion_names_the_id_of_the_document() {
        for (id, said) in [
            (bson::rawbson!(7), "db.orders.deleteOne({_id: 7})"),
            (
                bson::rawbson!({ "day": "a", "$n": 1 }),
                "db.orders.deleteOne({_id: {day: 'a', $n: 1}})",
            ),
        ] {
            assert_eq!(deletion("orders", &value_of(id.as_raw_bson_ref())), said);
        }
        let id = value_of(RawBsonRef::Int32(7));
        assert_eq!(
            deletion("stats", &id),
            "db.getCollection('stats').deleteOne({_id: 7})"
        );
    }

    #[test]
    fn a_whole_document_is_compared_key_by_key() {
        let read = rawdoc! { "_id": 1, "status": "paid", "n": 5, "at": { "a": 1 } };
        for (now, said) in [
            (
                rawdoc! { "_id": 1, "status": "sent", "n": 6, "at": { "a": 1 } },
                Some("status is now 'sent'"),
            ),
            (
                rawdoc! { "_id": 1, "status": "paid", "n": 5.0, "at": { "a": 1 } },
                Some("n is now Double(5)"),
            ),
            (
                rawdoc! { "_id": 1, "status": "paid", "at": { "a": 1 } },
                Some("n is no longer there"),
            ),
            (
                rawdoc! { "_id": 1, "status": "paid", "n": 5, "at": { "a": 1 }, "coupon": "X" },
                Some("coupon is now 'X'"),
            ),
            (
                rawdoc! { "_id": 1, "n": 5, "status": "paid", "at": { "a": 1 } },
                None,
            ),
            (read.clone(), None),
        ] {
            let found = difference(read.as_bytes(), now.as_bytes());
            assert_eq!(found.map(|it| it.to_string()).as_deref(), said, "{now:?}");
        }
    }

    #[test]
    fn a_collection_is_named_so_that_mongosh_finds_it() {
        for (name, said) in [
            ("orders", "db.orders"),
            ("Orders_2", "db.Orders_2"),
            ("daily-orders", "db.getCollection('daily-orders')"),
            ("shop.orders", "db.getCollection('shop.orders')"),
            ("2026", "db.getCollection('2026')"),
            ("stats", "db.getCollection('stats')"),
            ("_all", "db.getCollection('_all')"),
            ("größe", "db.getCollection('größe')"),
            ("it's", r"db.getCollection('it\'s')"),
        ] {
            assert_eq!(named(name), said);
        }
    }

    #[test]
    fn a_large_value_is_not_repeated() {
        let large = "x".repeat(MOST_COMPARED);
        let document = rawdoc! { "_id": 1, "a": large.as_str(), "b": [large.as_str()], "c": "x" };
        let changes = ["a", "b", "c"].map(|key| change(key, None));
        let made = update("o", document.as_bytes(), &changes).unwrap().unwrap();
        let filter = rawdoc! {
            "_id": 1, "a": { "$type": "string" }, "b": { "$type": "array" }, "c": "x",
        };
        assert_eq!(made.filter.0, filter.as_bytes());
    }

    #[test]
    fn a_text_that_is_no_utf8_goes_into_the_condition_as_it_is() {
        let mut document = rawdoc! { "_id": 1, "a": "aXX" }.into_bytes();
        let at = document.windows(2).position(|two| two == b"XX").unwrap();
        document[at] = 0xff;
        let made = update("o", &document, &[change("a", Some("'b'"))])
            .unwrap()
            .unwrap();
        assert!(made.filter.0.windows(3).any(|three| three == b"a\xffX"));
    }

    #[test]
    fn what_cannot_be_edited_says_why() {
        use NoDocumentEdit::{
            FromArray, Id, Item, KeyName, NoId, NoObject, Nowhere, Twice, TwoKeys,
        };
        for (path, reason) in [
            ("_id", Id),
            ("_id.a", Id),
            ("ref.$id", KeyName("$id".into())),
            ("address.", KeyName(String::new())),
            ("items.sku", FromArray("items.sku".into())),
            ("items.2.sku", Nowhere("items.2".into())),
            ("address.0", Nowhere("address.0".into())),
            (
                "coupon.code",
                NoObject {
                    key: "coupon".into(),
                    kind: "null",
                },
            ),
        ] {
            assert_eq!(refused(&[change(path, Some("1"))]), reason, "{path}");
        }
        let dotted = DocumentChange {
            at: vec![DocumentStep::Key("a.b".into())],
            to: None,
        };
        assert_eq!(refused(&[dotted]), KeyName("a.b".into()));
        assert_eq!(refused(&[change("items.0", None)]), Item);
        let whole = [change("address.city", None), change("address", Some("{}"))];
        assert_eq!(refused(&whole), Twice("address".into()));
        assert_eq!(
            refused(&[whole[1].clone(), whole[0].clone()]),
            Twice("address".into())
        );
        let same = [change("total", Some("1")), change("total", Some("2"))];
        assert_eq!(refused(&same), Twice("total".into()));

        let edit =
            |document: &RawDocumentBuf, path| may_edit(document.as_bytes(), &at(path), false);
        assert_eq!(edit(&rawdoc! { "a": 1 }, "a"), Err(NoId));
        let twice = rawdoc! { "_id": 1, "color": 1, "color": 2, "in": { "a": 1 } };
        assert_eq!(edit(&twice, "in.a"), Err(TwoKeys("color".into())));
        let inside = rawdoc! { "_id": 1, "in": { "a": 1, "a": 2 }, "b": 1 };
        assert_eq!(edit(&inside, "in.c"), Err(TwoKeys("a".into())));
        assert_eq!(edit(&inside, "b"), Ok(()));
        assert_eq!(edit(&inside, "new.key"), Ok(()));
        assert_eq!(edit(&order(), "items.1"), Ok(()));
        assert_eq!(edit(&order(), "_id"), Err(Id));

        let new = |document: &RawDocumentBuf, path| may_edit(document.as_bytes(), &at(path), true);
        assert_eq!(new(&order(), "_id"), Ok(()));
        assert_eq!(new(&rawdoc! { "_id": { "a": 1 } }, "_id.a"), Ok(()));
        assert_eq!(new(&rawdoc! { "a": 1 }, "a"), Ok(()));
        assert_eq!(new(&twice, "in.a"), Err(TwoKeys("color".into())));
    }

    #[test]
    fn every_change_the_server_would_overlook_is_seen() {
        let read = rawdoc! {
            "_id": 1, "status": "paid", "n": 5, "coupon": null, "at": { "city": "Hue", "to": "x" },
            "items": [{ "sku": "x" }, { "sku": "y" }],
        };
        let said = |now: &RawDocumentBuf, path: &str| {
            let changes = [change(path, Some("'new'"))];
            changed_since(read.as_bytes(), now.as_bytes(), &changes).map(|it| it.to_string())
        };
        let with = |key: &str, value: bson::RawBson| {
            let mut now = RawDocumentBuf::new();
            for (name, old) in read.iter().flatten() {
                match name.as_str() == key {
                    true => now.append(name, value.clone()),
                    false => now.append(name, old),
                }
            }
            now
        };
        for (path, now, message) in [
            (
                "status",
                with("status", "sent".into()),
                "status is now 'sent'",
            ),
            (
                "status",
                with("status", bson::rawbson!(["paid", "x"])),
                "status is now ['paid', 'x']",
            ),
            (
                "status",
                with("status", "PAID".into()),
                "status is now 'PAID'",
            ),
            ("n", with("n", 5.0.into()), "n is now Double(5)"),
            ("n", with("n", 5_i64.into()), "n is now NumberLong('5')"),
            (
                "coupon",
                rawdoc! { "_id": 1, "status": "paid" },
                "coupon is no longer there",
            ),
            (
                "items.0.sku",
                with(
                    "items",
                    bson::rawbson!([{ "sku": "x" }, { "sku": "x" }, { "sku": "y" }]),
                ),
                "items is now [{sku: 'x'}, {sku: 'x'}, {sku: 'y'}]",
            ),
            (
                "at",
                with("at", bson::rawbson!({ "to": "x", "city": "Hue" })),
                "at is now {to: 'x', city: 'Hue'}",
            ),
            (
                "at.city",
                with("at", bson::rawbson!([{ "city": "Hue" }])),
                "at.city is no longer there",
            ),
            (
                "new",
                {
                    let mut now = read.clone();
                    now.append(bson::cstr!("new"), 1);
                    now
                },
                "new is now 1",
            ),
        ] {
            assert_eq!(said(&now, path).as_deref(), Some(message), "{path}");
        }
        let other = with(
            "at",
            bson::rawbson!({ "city": "Hue", "to": "elsewhere", "more": 1 }),
        );
        for path in ["status", "at.city", "items.1.sku", "new", "at.new"] {
            assert_eq!(said(&other, path), None, "{path}");
        }
        let long = with("status", "y".repeat(200).into());
        assert_eq!(
            said(&long, "status"),
            Some(format!("status is now '{}…", "y".repeat(59)))
        );
    }

    #[test]
    fn a_document_holds_changes_only_as_they_were_typed() {
        let changes = [
            change("status", Some("'refunded'")),
            change("coupon", None),
            change("items.0.n", Some("6")),
        ];
        let holds = |now: RawDocumentBuf| holds(now.as_bytes(), &changes);
        assert!(holds(
            rawdoc! { "status": "refunded", "items": [{ "n": 6 }], "other": 1 }
        ));
        assert!(!holds(
            rawdoc! { "status": "refunded", "items": [{ "n": 6.0 }] }
        ));
        assert!(!holds(rawdoc! { "status": "paid", "items": [{ "n": 6 }] }));
        assert!(!holds(
            rawdoc! { "status": "refunded", "coupon": null, "items": [{ "n": 6 }] }
        ));
        assert!(!holds(rawdoc! { "status": "refunded" }));
    }

    #[test]
    fn a_key_without_a_value_takes_the_kind_most_have() {
        let mut bytes = Vec::new();
        let mut places = Vec::new();
        for document in [
            rawdoc! { "a": null, "at": { "city": 1 } },
            rawdoc! { "a": "x", "at": 1 },
            rawdoc! { "a": 1, "b": null },
            rawdoc! { "a": 2 },
            rawdoc! { "a": "y" },
            rawdoc! { "a": 1.5 },
        ] {
            let start = bytes.len() as u32;
            bytes.extend_from_slice(document.as_bytes());
            places.push(start..bytes.len() as u32);
        }
        let batch = Arc::new(DocumentBatch::new(bytes, places).unwrap());
        let usual = |path: &[&str]| {
            let path: Vec<String> = path.iter().map(|key| (*key).to_owned()).collect();
            usual_kind(&[Arc::clone(&batch), Arc::clone(&batch)], &path)
        };
        assert_eq!(usual(&["a"]), Some("string"), "met first among equals");
        assert_eq!(usual(&["at", "city"]), Some("int"));
        assert_eq!(usual(&["b"]), None);
        assert_eq!(usual(&["none"]), None);
    }

    #[test]
    fn a_place_in_the_tree_is_a_path_by_keys() {
        let steps = |places: &[usize]| steps(order().as_bytes(), places);
        assert_eq!(steps(&[6, 1, 0]), Some(at("items.1.sku")));
        assert_eq!(steps(&[5, 1, 0]), Some(at("address.geo.lat")));
        assert_eq!(steps(&[0]), Some(at("_id")));
        assert_eq!(steps(&[6, 9]), None);
        assert_eq!(steps(&[1, 0]), None);
        let text = edited_text(order().as_bytes(), &at("items.1")).unwrap();
        assert_eq!(
            (text.kind, text.text.as_str()),
            ("object", "{\n  sku: 'S2',\n  n: 1\n}")
        );
        assert_eq!(edited_text(order().as_bytes(), &at("none")), None);
        let id = id(order().as_bytes()).unwrap();
        assert_eq!(id, value_of(RawBsonRef::Int32(7)));
    }
}
