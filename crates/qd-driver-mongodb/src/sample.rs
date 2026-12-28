//! What a change would make of a document, found out without a write. `$set`, `$unset` and
//! `$rename` are done here. What takes arithmetic, or an order between kinds, the server computes
//! in a command that reads; of the other operators only what there is now is shown.

use bson::raw::RawElement;
use bson::spec::ElementType;
use bson::{RawArray, RawBsonRef, RawDocument, RawDocumentBuf, rawdoc};
use qd_core::{BulkSample, DocumentBytes, DocumentNode, DocumentValue, SampledAfter, SampledKey};

use crate::edit::{ID, id};
use crate::raw::{Raw, Slice, only};
use crate::tree::nodes;
use crate::value::kind;

/// The most keys of one document that are shown.
const MOST_KEYS: usize = 20;

/// What the server is asked to compute, and for which key of which document.
#[derive(Default)]
pub(crate) struct Asked {
    expressions: Raw,
    of: Vec<Computed>,
}

struct Computed {
    document: usize,
    key: usize,
    /// The kinds of the value there and of the one in the change, both whole numbers: a result
    /// that is none was too large.
    whole: bool,
}

impl Asked {
    /// The stages that compute it, over any one document of the collection.
    pub fn stages(self) -> Option<(Vec<DocumentBytes>, Answers)> {
        if self.of.is_empty() {
            return None;
        }
        let mut project = Raw::default();
        project.put_bool(ID, false);
        project.put_array("r", &self.expressions.finish());
        let mut stage = Raw::default();
        stage.put_document("$project", &project.finish());
        let stages = vec![
            DocumentBytes(rawdoc! { "$limit": 1 }.into_bytes()),
            DocumentBytes(stage.finish()),
        ];
        Some((stages, Answers(self.of)))
    }

    fn ask(&mut self, expression: &[u8], of: Computed) {
        let place = self.of.len().to_string();
        self.expressions.put_document(&place, expression);
        self.of.push(of);
    }
}

pub(crate) struct Answers(Vec<Computed>);

impl Answers {
    /// `answer` is the document that the stages of [`Asked`] made.
    pub fn put_into(self, samples: &mut [BulkSample], answer: &[u8]) {
        let Ok(answer) = RawDocument::from_bytes(answer) else {
            return;
        };
        let values = answer.get_array("r").into_iter();
        let values = values
            .flat_map(RawArray::iter_elements)
            .map_while(Result::ok);
        for (of, value) in self.0.into_iter().zip(values) {
            let key = samples.get_mut(of.document);
            let Some(key) = key.and_then(|it| it.keys.get_mut(of.key)) else {
                continue;
            };
            key.after = match of.whole && value.element_type() == ElementType::Double {
                true => SampledAfter::Refused {
                    here: "too large".into(),
                    why: "the number would be too large".into(),
                },
                false => SampledAfter::Is(Some(shown(Slice::of(answer.as_bytes(), &value)))),
            };
        }
    }
}

/// `documents` as they are, for a delete.
pub(crate) fn plain(document: &[u8]) -> Option<BulkSample> {
    Some(BulkSample {
        id: id(document)?,
        document: DocumentBytes(document.to_vec()),
        keys: Vec::new(),
        more: 0,
        refused: None,
    })
}

/// `document`, the one at `place` of the samples, with what the update operators make of it.
pub(crate) fn of_operators(
    document: &[u8],
    place: usize,
    operators: &RawDocument,
    asked: &mut Asked,
) -> Option<BulkSample> {
    let mut sample = plain(document)?;
    let operators = operators.iter_elements().map_while(Result::ok);
    for operator in operators {
        let name = operator.key().as_str();
        let Ok(RawBsonRef::Document(keys)) = operator.value() else {
            continue;
        };
        for entry in keys.iter_elements().map_while(Result::ok) {
            let path = entry.key().as_str();
            let by = Slice::of(keys.as_bytes(), &entry);
            if name == "$rename" {
                if let Ok(RawBsonRef::String(to)) = entry.value() {
                    rename(document, path, to, &mut sample);
                }
                continue;
            }
            if sample.keys.len() == MOST_KEYS {
                sample.more += 1;
                continue;
            }
            let found = find(document, path);
            let after = match &found {
                _ if path.split('.').any(|step| step.starts_with('$')) => SampledAfter::NotShown,
                Place::Blocked { .. } if name == "$unset" => SampledAfter::Is(None),
                Place::Blocked { key, kind } => blocked(path, key, kind),
                Place::Value { item: true, .. } if name == "$unset" => {
                    SampledAfter::Is(Some(null()))
                }
                _ if name == "$unset" => SampledAfter::Is(None),
                _ if name == "$set" => SampledAfter::Is(Some(shown(by))),
                _ if matches!(name, "$inc" | "$mul" | "$min" | "$max") => {
                    let key = sample.keys.len();
                    compute(document, name, &found, by, (place, key), asked)
                }
                _ => SampledAfter::NotShown,
            };
            let before = found.value(document).map(shown);
            sample.keys.push(SampledKey {
                path: path.to_owned(),
                before,
                after,
            });
        }
    }
    Some(sample)
}

/// `document` with what is another value in `after`, the same one once the stages have run.
pub(crate) fn of_stages(document: &[u8], after: &[u8]) -> Option<BulkSample> {
    let mut sample = plain(document)?;
    let before = RawDocument::from_bytes(document).ok()?;
    let after = RawDocument::from_bytes(after).ok()?;
    let new_id = after.iter_elements().map_while(Result::ok);
    let mut new_id = new_id.filter(|it| it.key().as_str() == ID);
    if let Some(new) = new_id.next()
        && Some(Slice::of(after.as_bytes(), &new).into_value()) != id(document)
    {
        sample.refused = Some(format!("{ID} can't be changed"));
    }
    let mut keys = Vec::new();
    differences(before, after, "", &mut keys);
    sample.more = keys.len().saturating_sub(MOST_KEYS);
    keys.truncate(MOST_KEYS);
    sample.keys = keys;
    Some(sample)
}

fn differences(
    before: &RawDocument,
    after: &RawDocument,
    inside: &str,
    keys: &mut Vec<SampledKey>,
) {
    let elements = |document: &RawDocument| -> Vec<(String, Option<DocumentValue>)> {
        let elements = document.iter_elements().map_while(Result::ok);
        let value = |it: &RawElement<'_>| Slice::of(document.as_bytes(), it).into_value();
        let named = elements.map(|it| (it.key().as_str().to_owned(), Some(value(&it))));
        named
            .filter(|(key, _)| !inside.is_empty() || key != ID)
            .collect()
    };
    let (was, mut now) = (elements(before), elements(after));
    let mut both: Vec<_> = was
        .into_iter()
        .map(|(key, was)| {
            let place = now.iter().position(|(other, _)| *other == key);
            let is = place.and_then(|place| now.remove(place).1);
            (key, was, is)
        })
        .collect();
    both.extend(now.into_iter().map(|(key, is)| (key, None, is)));
    for (key, was, is) in both {
        if was == is {
            continue;
        }
        let path = match inside {
            "" => key,
            _ => format!("{inside}.{key}"),
        };
        if let (Some(was), Some(is)) = (&was, &is)
            && let (Some(was), Some(is)) = (object(was), object(is))
        {
            differences(was, is, &path, keys);
            continue;
        }
        let node = |value: Option<DocumentValue>| value.map(node);
        keys.push(SampledKey {
            path,
            before: node(was),
            after: SampledAfter::Is(node(is)),
        });
    }
}

fn object(value: &DocumentValue) -> Option<&RawDocument> {
    only(value)?.value().ok()?.as_document()
}

enum Place<'a> {
    Value {
        element: RawElement<'a>,
        /// It is an element of an array itself.
        item: bool,
        /// An array is on the way.
        in_array: bool,
    },
    Missing {
        in_array: bool,
    },
    /// `key` holds a value that has no such key.
    Blocked {
        key: String,
        kind: &'static str,
    },
}

impl<'a> Place<'a> {
    fn value(&self, document: &'a [u8]) -> Option<Slice<'a>> {
        match self {
            Self::Value { element, .. } => Some(Slice::of(document, element)),
            _ => None,
        }
    }
}

/// As the server follows a path in an update: `0` is a place in an array, and a key in an object.
fn find<'a>(document: &'a [u8], path: &str) -> Place<'a> {
    let steps: Vec<&str> = path.split('.').collect();
    let mut in_array = false;
    let Ok(root) = RawDocument::from_bytes(document) else {
        return Place::Missing { in_array };
    };
    let mut branch = RawBsonRef::Document(root);
    for (level, step) in steps.iter().enumerate() {
        let (found, item) = match branch {
            RawBsonRef::Document(object) => {
                let mut keys = object.iter_elements().map_while(Result::ok);
                (keys.find(|it| it.key().as_str() == *step), false)
            }
            RawBsonRef::Array(items) => {
                in_array = true;
                let is_place = step.bytes().all(|it| it.is_ascii_digit())
                    && (*step == "0" || !step.starts_with('0'));
                if !is_place {
                    return Place::Blocked {
                        key: steps[..level].join("."),
                        kind: "array",
                    };
                }
                let place = step.parse().unwrap_or(usize::MAX);
                (items.iter_elements().map_while(Result::ok).nth(place), true)
            }
            _ => return Place::Missing { in_array },
        };
        let Some(element) = found else {
            return Place::Missing { in_array };
        };
        if level + 1 == steps.len() {
            return Place::Value {
                element,
                item,
                in_array,
            };
        }
        let kind = kind(&element);
        branch = match element.value() {
            Ok(inside @ (RawBsonRef::Document(_) | RawBsonRef::Array(_))) => inside,
            _ => {
                let key = steps[..=level].join(".");
                return Place::Blocked { key, kind };
            }
        };
    }
    Place::Missing { in_array }
}

fn blocked(path: &str, key: &str, kind: &str) -> SampledAfter {
    let step = path[key.len()..].trim_start_matches('.').split('.').next();
    let step = step.unwrap_or_default();
    match kind {
        "array" => SampledAfter::Refused {
            here: format!("{key} is an array"),
            why: format!("{key} is an array, and {step} is not the place of an element"),
        },
        _ => SampledAfter::Refused {
            here: format!("{key} is of type {kind}"),
            why: format!("{key} holds a value of type {kind}, so it can't have the key {step}"),
        },
    }
}

fn rename(document: &[u8], from: &str, to: &str, sample: &mut BulkSample) {
    let (source, target) = (find(document, from), find(document, to));
    let (was, over) = (source.value(document), target.value(document));
    let refused = |key: &str| SampledAfter::Refused {
        here: "inside an array".into(),
        why: format!("$rename can't reach {key} inside an array"),
    };
    let after = match (&source, &target) {
        (Place::Value { in_array: true, .. }, _) => {
            (refused(from), SampledAfter::Is(over.map(shown)))
        }
        (Place::Value { .. }, Place::Blocked { key, kind }) => {
            (SampledAfter::Is(was.map(shown)), blocked(to, key, kind))
        }
        (
            Place::Value { .. },
            Place::Value { in_array: true, .. } | Place::Missing { in_array: true },
        ) => (SampledAfter::Is(was.map(shown)), refused(to)),
        (Place::Value { .. }, _) => (SampledAfter::Is(None), SampledAfter::Is(was.map(shown))),
        // Unlike `$unset`, which takes such a path for a key that is not there.
        (Place::Blocked { key, kind }, _) => {
            (blocked(from, key, kind), SampledAfter::Is(over.map(shown)))
        }
        // Nothing to rename leaves the other key as it is.
        _ => (SampledAfter::Is(None), SampledAfter::Is(over.map(shown))),
    };
    for (path, before, after) in [(from, was, after.0), (to, over, after.1)] {
        if sample.keys.len() == MOST_KEYS {
            sample.more += 1;
            continue;
        }
        sample.keys.push(SampledKey {
            path: path.to_owned(),
            before: before.map(shown),
            after,
        });
    }
}

fn is_number(kind: ElementType) -> bool {
    kind == ElementType::Double || kind == ElementType::Decimal128 || is_whole(kind)
}

fn is_whole(kind: ElementType) -> bool {
    matches!(kind, ElementType::Int32 | ElementType::Int64)
}

fn compute(
    document: &[u8],
    operator: &str,
    found: &Place<'_>,
    by: Slice<'_>,
    (place, key): (usize, usize),
    asked: &mut Asked,
) -> SampledAfter {
    let before = found.value(document);
    let arithmetic = matches!(operator, "$inc" | "$mul");
    let expression = match before {
        None if operator != "$mul" => return SampledAfter::Is(Some(shown(by))),
        // Of the kind of the number in the change.
        None => list("$multiply", &[&literal(by), &int(0)]),
        Some(before) if arithmetic && !is_number(before.kind()) => {
            return SampledAfter::Refused {
                here: "not a number".into(),
                why: format!("{operator} needs a number"),
            };
        }
        Some(before) if arithmetic => {
            let sum = if operator == "$inc" {
                "$add"
            } else {
                "$multiply"
            };
            kept_when_equal(before, list(sum, &[&literal(before), &literal(by)]))
        }
        Some(before) => {
            let compare = if operator == "$min" { "$lt" } else { "$gt" };
            let (is, by) = (literal(before), literal(by));
            condition(list(compare, &[&by, &is]), &by, &is)
        }
    };
    let whole = arithmetic && before.is_some_and(|it| is_whole(it.kind())) && is_whole(by.kind());
    asked.ask(
        expression.as_bytes(),
        Computed {
            document: place,
            key,
            whole,
        },
    );
    // Until the answer comes.
    SampledAfter::NotShown
}

fn literal(value: Slice<'_>) -> RawDocumentBuf {
    let mut literal = Raw::default();
    literal.put("$literal", value);
    built(literal)
}

fn int(value: i32) -> RawDocumentBuf {
    rawdoc! { "$literal": value }
}

fn built(raw: Raw) -> RawDocumentBuf {
    RawDocumentBuf::from_bytes(raw.finish()).unwrap_or_default()
}

fn list(operator: &str, of: &[&RawDocument]) -> RawDocumentBuf {
    let mut items = Raw::default();
    for (at, item) in of.iter().enumerate() {
        items.put_document(&at.to_string(), item.as_bytes());
    }
    let mut out = Raw::default();
    out.put_array(operator, &items.finish());
    built(out)
}

fn condition(when: RawDocumentBuf, then: &RawDocument, or: &RawDocument) -> RawDocumentBuf {
    list("$cond", &[&when, then, or])
}

/// An update leaves a number alone that the result equals: `0.00` times 5 stays `0.00`.
fn kept_when_equal(before: Slice<'_>, result: RawDocumentBuf) -> RawDocumentBuf {
    let is = literal(before);
    let of_it = rawdoc! { "$ifNull": ["$$r", null] };
    let kind = |of: &RawDocument| {
        let mut kind = Raw::default();
        kind.put_document("$type", of.as_bytes());
        built(kind)
    };
    let equal = list("$eq", &[&of_it, &is]);
    let same_kind = list("$eq", &[&kind(&of_it), &kind(&is)]);
    let within = condition(list("$and", &[&equal, &same_kind]), &is, &of_it);
    rawdoc! { "$let": { "vars": { "r": result }, "in": within } }
}

fn shown(value: Slice<'_>) -> DocumentNode {
    node(value.into_value())
}

fn node(value: DocumentValue) -> DocumentNode {
    let mut node = nodes(&value.0.0, &[], 0..1).nodes.remove(0);
    node.key = None;
    node
}

fn null() -> DocumentNode {
    node(crate::kinds::null())
}

#[cfg(test)]
mod tests {
    use bson::{Bson, Document, doc};

    use super::*;

    fn sample(document: &Document, change: Document) -> (BulkSample, Asked) {
        let (document, change) = (document.to_vec().unwrap(), change.to_vec().unwrap());
        let change = RawDocument::from_bytes(&change).unwrap();
        let mut asked = Asked::default();
        let sample = of_operators(&document, 0, change, &mut asked).unwrap();
        (sample, asked)
    }

    /// `path: before → after`, for each key.
    fn told(sample: &BulkSample) -> Vec<String> {
        let text = |node: &Option<DocumentNode>| {
            let text = node.as_ref().map(|node| node.text.clone());
            text.unwrap_or_else(|| "(none)".into())
        };
        let told = |key: &SampledKey| {
            let after = match &key.after {
                SampledAfter::Is(node) => text(node),
                SampledAfter::Refused { here, .. } => format!("! {here}"),
                SampledAfter::NotShown => "?".into(),
            };
            format!("{}: {} → {after}", key.path, text(&key.before))
        };
        sample.keys.iter().map(told).collect()
    }

    fn order() -> Document {
        doc! {
            "_id": 1, "status": "open", "total": 100, "note": null,
            "address": { "city": "Hue", "0": "zero" }, "tags": ["a", "b"],
            "items": [{ "sku": "S1" }],
        }
    }

    #[test]
    fn a_path_leads_where_the_server_follows_it() {
        for (path, after) in [
            ("status", "status: open → x"),
            ("new", "new: (none) → x"),
            ("address.city", "address.city: Hue → x"),
            ("address.0", "address.0: zero → x"),
            ("address.a.b", "address.a.b: (none) → x"),
            ("tags.0", "tags.0: a → x"),
            ("tags.7", "tags.7: (none) → x"),
            ("items.0.sku", "items.0.sku: S1 → x"),
            ("tags.00", "tags.00: (none) → ! tags is an array"),
            ("tags.first", "tags.first: (none) → ! tags is an array"),
            ("items.sku", "items.sku: (none) → ! items is an array"),
            ("total.a", "total.a: (none) → ! total is of type int"),
            ("note.a.b", "note.a.b: (none) → ! note is of type null"),
            ("tags.$[]", "tags.$[]: (none) → ?"),
        ] {
            let (sample, asked) = sample(&order(), doc! { "$set": { path: "x" } });
            assert_eq!(told(&sample), [after]);
            assert!(asked.stages().is_none());
        }
        let (blocked, _) = sample(&order(), doc! { "$set": { "total.a": 1 } });
        let why = "total holds a value of type int, so it can't have the key a";
        assert_eq!(blocked.refusal(), Some(why));
        let (blocked, _) = sample(&order(), doc! { "$set": { "items.sku.x": 1 } });
        let why = "items is an array, and sku is not the place of an element";
        assert_eq!(blocked.refusal(), Some(why));
    }

    #[test]
    fn unset_leaves_a_hole_in_an_array_and_takes_a_path_that_leads_nowhere() {
        let change = doc! { "$unset": { "status": "", "tags.0": "", "total.a": "", "none": "" } };
        let (sample, _) = sample(&order(), change);
        assert_eq!(
            told(&sample),
            [
                "status: open → (none)",
                "tags.0: a → NULL",
                "total.a: (none) → (none)",
                "none: (none) → (none)",
            ]
        );
        assert_eq!(sample.refusal(), None);
    }

    #[test]
    fn rename_shows_both_keys() {
        for (from, to, after) in [
            (
                "status",
                "state",
                ["status: open → (none)", "state: (none) → open"],
            ),
            (
                "status",
                "total",
                ["status: open → (none)", "total: 100 → open"],
            ),
            (
                "none",
                "total",
                ["none: (none) → (none)", "total: 100 → 100"],
            ),
            (
                "tags.0",
                "x",
                ["tags.0: a → ! inside an array", "x: (none) → (none)"],
            ),
            (
                "status",
                "tags.0",
                ["status: open → open", "tags.0: a → ! inside an array"],
            ),
            (
                "status",
                "total.a",
                [
                    "status: open → open",
                    "total.a: (none) → ! total is of type int",
                ],
            ),
            (
                "total.a",
                "x",
                [
                    "total.a: (none) → ! total is of type int",
                    "x: (none) → (none)",
                ],
            ),
        ] {
            let (sample, _) = sample(&order(), doc! { "$rename": { from: to } });
            assert_eq!(told(&sample), after);
        }
    }

    #[test]
    fn the_server_is_asked_for_what_takes_arithmetic() {
        let change = doc! {
            "$inc": { "total": 1, "status": 1, "new": 5 }, "$max": { "note": 1 },
            "$push": { "tags": "c" },
        };
        let (mut sample, asked) = sample(&order(), change);
        let before = [
            "total: 100 → ?",
            "status: open → ! not a number",
            "new: (none) → 5",
            "note: NULL → ?",
            "tags: [\"a\",\"b\"] → ?",
        ];
        assert_eq!(told(&sample), before);
        assert_eq!(sample.refusal(), Some("$inc needs a number"));
        let (stages, answers) = asked.stages().unwrap();
        assert_eq!(stages.len(), 2);
        let answer = doc! { "r": [101, 1] }.to_vec().unwrap();
        answers.put_into(std::slice::from_mut(&mut sample), &answer);
        assert_eq!(sample.keys[0].after, SampledAfter::Is(Some(int_node(101))));
        assert_eq!(told(&sample)[3], "note: NULL → 1");
        assert_eq!(told(&sample)[4], before[4]);
    }

    fn int_node(value: i32) -> DocumentNode {
        let document = doc! { "v": value }.to_vec().unwrap();
        let mut node = nodes(&document, &[], 0..1).nodes.remove(0);
        node.key = None;
        node
    }

    /// The server adds two whole numbers up into a `double` when they are too large, and an
    /// update refuses that.
    #[test]
    fn a_whole_number_that_grows_too_large_is_refused() {
        for (by, refused) in [(Bson::from(1_i64), true), (Bson::from(1.5), false)] {
            let document = doc! { "_id": 1, "n": i64::MAX };
            let (mut sample, asked) = sample(&document, doc! { "$inc": { "n": by } });
            let answer = doc! { "r": [9.223372036854776e18] }.to_vec().unwrap();
            let (_, answers) = asked.stages().unwrap();
            answers.put_into(std::slice::from_mut(&mut sample), &answer);
            let why = refused.then_some("the number would be too large");
            assert_eq!(sample.refusal(), why);
        }
    }

    #[test]
    fn only_the_first_keys_are_shown() {
        let many: Document = (0..25).map(|n| (format!("k{n}"), n.into())).collect();
        let (some, _) = sample(&order(), doc! { "$set": many.clone() });
        assert_eq!((some.keys.len(), some.more), (20, 5));
        let mut after = order();
        after.extend(many);
        let (before, after) = (order().to_vec().unwrap(), after.to_vec().unwrap());
        let some = of_stages(&before, &after).unwrap();
        assert_eq!((some.keys.len(), some.more), (20, 5));
    }

    #[test]
    fn stages_show_what_is_another_value() {
        let after = doc! {
            "_id": 1, "status": "open", "total": 100_i64, "note": null,
            "address": { "city": "Hanoi", "zip": 1 }, "tags": ["a"],
        };
        let (before, after) = (order().to_vec().unwrap(), after.to_vec().unwrap());
        let sample = of_stages(&before, &after).unwrap();
        let mut keys = told(&sample);
        // An array is shown as one value.
        assert!(keys.pop().unwrap().ends_with(" → (none)"));
        assert_eq!(
            keys,
            [
                "total: 100 → 100",
                "address.city: Hue → Hanoi",
                "address.0: zero → (none)",
                "address.zip: (none) → 1",
                "tags: [\"a\",\"b\"] → [\"a\"]",
            ]
        );
        assert_eq!(sample.refusal(), None);

        let same = of_stages(&before, &before).unwrap();
        assert!(same.keys.is_empty());
        let other = doc! { "_id": 2 }.to_vec().unwrap();
        let other = of_stages(&before, &other).unwrap();
        assert_eq!(other.refusal(), Some("_id can't be changed"));
    }
}
