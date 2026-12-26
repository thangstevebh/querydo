//! What the server says when it does not take a write, in words that name the key and the value.

use bson::raw::RawElement;
use bson::{RawBsonRef, RawDocument};
use qd_core::WriteRefusal;

use crate::edit::told;
use crate::notation::typed::push_entries;
use crate::value::CUT_OFF;
use crate::wire::{Refusal, number};

const DUPLICATE: i64 = 11_000;
const RULES: i64 = 121;
/// Put by newer servers in front of what older ones say, with the name of the command.
const NOISE: [&str; 2] = ["Plan executor error during ", " :: caused by :: "];
/// The most characters of the server's own account of a rule.
const ACCOUNT: usize = 300;
const MOST_LEVELS: usize = 20;

/// Of one of the `writeErrors` in an answer.
pub(crate) fn of(error: &RawDocument) -> WriteRefusal {
    let message = error.get_str("errmsg").unwrap_or("the server refused it");
    let found = match number(error, "code") {
        Some(DUPLICATE) => duplicate(error, message),
        Some(RULES) => rules(error),
        _ => None,
    };
    let (keys, said) = found.unwrap_or_else(|| (Vec::new(), plain(message)));
    WriteRefusal {
        busy: number(error, "code") == Some(Refusal::WRITE_CONFLICT),
        keys,
        said,
    }
}

/// Of an answer that refuses the command as a whole.
pub(crate) fn of_command(refusal: &Refusal) -> WriteRefusal {
    // The server puts this label on a transaction that took too long as well.
    let passes = refusal.has_label("TransientTransactionError")
        && refusal.code != Refusal::NO_SUCH_TRANSACTION;
    // The whole command comes after it, with every value.
    let said = match refusal.message().split_once(" to execute command ") {
        Some((who, _)) => format!("{who} to change documents"),
        None => plain(refusal.message()),
    };
    WriteRefusal {
        busy: refusal.code == Refusal::WRITE_CONFLICT || passes,
        keys: Vec::new(),
        said,
    }
}

fn plain(message: &str) -> String {
    let [before, after] = NOISE;
    let noisy = message.strip_prefix(before);
    let said = noisy.and_then(|rest| Some(rest.split_once(after)?.1));
    said.unwrap_or(message).trim_end_matches('.').to_owned()
}

fn duplicate(error: &RawDocument, message: &str) -> Option<(Vec<String>, String)> {
    let values = error.get_document("keyValue").ok()?;
    let (mut keys, mut said) = (Vec::new(), Vec::new());
    for element in values.iter_elements() {
        let element = element.ok()?;
        let key = element.key().as_str();
        said.push(format!("{key}: {}", told(&element)));
        keys.push(key.to_owned());
    }
    // The name of the index is in the message only.
    let index = message.split_once(" index: ").and_then(|(_, rest)| {
        let end = rest
            .find(" collation: ")
            .or_else(|| rest.find(" dup key: "))?;
        Some(format!(" (unique index {})", &rest[..end]))
    });
    let said = format!(
        "another document already has {}{}",
        said.join(", "),
        index.unwrap_or_default()
    );
    Some((keys, said))
}

/// A rule of the collection that the document broke.
struct Broken {
    key: String,
    /// `total: -5, it must be 0 or more`; `None` for a rule without words here.
    said: Option<String>,
}

fn rules(error: &RawDocument) -> Option<(Vec<String>, String)> {
    let details = error
        .get_document("errInfo")
        .ok()?
        .get_document("details")
        .ok()?;
    let mut broken = Vec::new();
    look(details, "", 0, &mut broken);
    let mut keys: Vec<String> = Vec::new();
    for rule in broken.iter().filter(|rule| !rule.key.is_empty()) {
        if !keys.contains(&rule.key) {
            keys.push(rule.key.clone());
        }
    }
    let known = broken.iter().find_map(|rule| rule.said.as_ref());
    let said = match known {
        Some(known) => {
            let more = match broken.len() - 1 {
                0 => String::new(),
                more => format!(" (and {more} more)"),
            };
            format!("the rules of this collection {known}{more}")
        }
        None => {
            let mut account = String::new();
            push_entries(&mut account, details.iter_elements().map(Result::ok), 0);
            if let Some((at, _)) = account.char_indices().nth(ACCOUNT) {
                account.truncate(at);
                account.push_str(CUT_OFF);
            }
            format!("the rules of this collection refuse it: {account}")
        }
    };
    Some((keys, said))
}

fn documents<'a>(document: &'a RawDocument, key: &str) -> Vec<&'a RawDocument> {
    let items = document.get_array(key).ok();
    let items = items
        .into_iter()
        .flat_map(|items| items.into_iter().flatten());
    items.filter_map(|item| item.as_document()).collect()
}

/// `details` of the server, which has a rule inside a rule for a key inside an object.
fn look(details: &RawDocument, path: &str, level: usize, broken: &mut Vec<Broken>) {
    let operator = details.get_str("operatorName").unwrap_or_default();
    let inside = |key: &str| match path {
        "" => key.to_owned(),
        _ => format!("{path}.{key}"),
    };
    if level > MOST_LEVELS {
        return;
    }
    match operator {
        "$jsonSchema" => {
            for rule in documents(details, "schemaRulesNotSatisfied") {
                look(rule, path, level + 1, broken);
            }
        }
        "$and" | "allOf" => {
            for clause in documents(details, "clausesNotSatisfied") {
                if let Ok(rule) = clause.get_document("details") {
                    look(rule, path, level + 1, broken);
                }
            }
        }
        "properties" => {
            for property in documents(details, "propertiesNotSatisfied") {
                let name = property.get_str("propertyName").unwrap_or_default();
                for rule in documents(property, "details") {
                    look(rule, &inside(name), level + 1, broken);
                }
            }
        }
        "required" => {
            let missing = details.get_array("missingProperties").ok();
            for key in missing
                .into_iter()
                .flat_map(|keys| keys.into_iter().flatten())
            {
                let key = inside(key.as_str().unwrap_or_default());
                let said = Some(format!("need the key {key}"));
                broken.push(Broken { key, said });
            }
        }
        _ => {
            let as_set = details.get_document("specifiedAs").ok();
            // Outside of a schema the rule names its key: `{total: {$gte: 0}}`.
            let named = as_set
                .filter(|_| operator.starts_with('$'))
                .and_then(|rule| {
                    let element = rule.iter_elements().next()?.ok()?;
                    let key = element.key().as_str();
                    (!key.starts_with('$')).then(|| (key, element.value().ok()))
                });
            let (key, rule) = match named {
                Some((key, rule)) => (key.to_owned(), rule.and_then(|rule| rule.as_document())),
                None => (path.to_owned(), as_set),
            };
            let must = rule.and_then(|rule| must(operator, rule));
            let said = match (find(details, "consideredValue"), must) {
                (Some(value), Some(must)) => {
                    Some(format!("refuse {key}: {}, it must {must}", told(&value)))
                }
                _ => None,
            };
            broken.push(Broken { key, said });
        }
    }
}

fn find<'a>(document: &'a RawDocument, key: &str) -> Option<RawElement<'a>> {
    let mut elements = document.iter_elements().flatten();
    elements.find(|element| element.key().as_str() == key)
}

/// What goes after `it must`. `rule` is the part of the collection's rules with the operator.
fn must(operator: &str, rule: &RawDocument) -> Option<String> {
    let told_of = |key: &str| Some(told(&find(rule, key)?));
    let excludes = |key: &str| rule.get_bool(key).unwrap_or(false);
    let list = |key: &str| {
        let element = find(rule, key)?;
        let one_of: Vec<String> = match element.value().ok()? {
            RawBsonRef::Array(items) => items
                .iter_elements()
                .flatten()
                .map(|it| told(&it))
                .collect(),
            _ => vec![told(&element)],
        };
        const TOLD: usize = 8;
        let more = if one_of.len() > TOLD { ", …" } else { "" };
        Some(format!(
            "{}{more}",
            one_of[..one_of.len().min(TOLD)].join(", ")
        ))
    };
    let kinds = |key: &str| Some(list(key)?.replace('\'', "").replace(", ", " or "));
    let characters = |key: &str| {
        let count = number(rule, key)?;
        Some(format!(
            "{count} character{}",
            if count == 1 { "" } else { "s" }
        ))
    };
    Some(match operator {
        "minimum" if excludes("exclusiveMinimum") => {
            format!("be more than {}", told_of("minimum")?)
        }
        "minimum" => format!("be {} or more", told_of("minimum")?),
        "maximum" if excludes("exclusiveMaximum") => {
            format!("be less than {}", told_of("maximum")?)
        }
        "maximum" => format!("be {} or less", told_of("maximum")?),
        "$gt" => format!("be more than {}", told_of("$gt")?),
        "$gte" => format!("be {} or more", told_of("$gte")?),
        "$lt" => format!("be less than {}", told_of("$lt")?),
        "$lte" => format!("be {} or less", told_of("$lte")?),
        "$eq" => format!("be {}", told_of("$eq")?),
        "$ne" => format!("not be {}", told_of("$ne")?),
        "enum" => format!("be one of {}", list("enum")?),
        "$in" => format!("be one of {}", list("$in")?),
        "bsonType" => format!("be of type {}", kinds("bsonType")?),
        "type" => format!("be of type {}", kinds("type")?),
        "$type" => format!("be of type {}", kinds("$type")?),
        "pattern" => format!("match {}", rule.get_str("pattern").ok()?),
        "minLength" => format!("have at least {}", characters("minLength")?),
        "maxLength" => format!("have at most {}", characters("maxLength")?),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use bson::raw::CString;
    use bson::{RawArrayBuf, RawDocumentBuf, rawdoc};

    use super::*;

    fn rule(details: RawDocumentBuf) -> (Vec<String>, String) {
        let error = rawdoc! {
            "index": 0, "code": 121,
            "errmsg": "Plan executor error during update :: caused by :: Document failed validation",
            "errInfo": { "failingDocumentId": 1, "details": details },
        };
        let refusal = of(&error);
        assert!(!refusal.busy);
        (refusal.keys, refusal.said)
    }

    fn schema(key: &str, details: RawDocumentBuf) -> (Vec<String>, String) {
        rule(
            rawdoc! { "operatorName": "$jsonSchema", "schemaRulesNotSatisfied": [{
                "operatorName": "properties",
                "propertiesNotSatisfied": [{ "propertyName": key, "details": [details] }],
            }] },
        )
    }

    #[test]
    fn a_value_taken_names_its_key_and_its_index() {
        for message in [
            "E11000 duplicate key error collection: shop.orders index: number_1 dup key: { number: 17 }",
            "Plan executor error during update :: caused by :: E11000 duplicate key error collection: \
             shop.orders index: number_1 collation: { locale: \"en\" } dup key: { number: 17 }",
        ] {
            let refusal = of(&rawdoc! {
                "code": 11000, "errmsg": message, "keyPattern": { "number": 1 },
                "keyValue": { "number": 17 },
            });
            assert_eq!(
                refusal.said,
                "another document already has number: 17 (unique index number_1)"
            );
            assert_eq!(refusal.keys, ["number"]);
        }
        let two = of(&rawdoc! {
            "code": 11000, "errmsg": "E11000", "keyValue": { "a.b": "x", "c": null },
        });
        assert_eq!(two.said, "another document already has a.b: 'x', c: null");
        assert_eq!(two.keys, ["a.b", "c"]);
    }

    #[test]
    fn a_rule_of_a_schema_is_said_in_words() {
        for (details, said) in [
            (
                rawdoc! { "operatorName": "minimum", "specifiedAs": { "minimum": 0 }, "consideredValue": -5 },
                "refuse total: -5, it must be 0 or more",
            ),
            (
                rawdoc! {
                    "operatorName": "minimum",
                    "specifiedAs": { "minimum": 0, "exclusiveMinimum": true }, "consideredValue": 0,
                },
                "refuse total: 0, it must be more than 0",
            ),
            (
                rawdoc! {
                    "operatorName": "bsonType", "specifiedAs": { "bsonType": ["decimal", "int"] },
                    "consideredValue": "x", "consideredType": "string",
                },
                "refuse total: 'x', it must be of type decimal or int",
            ),
            (
                rawdoc! {
                    "operatorName": "enum", "specifiedAs": { "enum": ["paid", "sent"] },
                    "consideredValue": "lost",
                },
                "refuse total: 'lost', it must be one of 'paid', 'sent'",
            ),
            (
                rawdoc! {
                    "operatorName": "maxLength", "specifiedAs": { "maxLength": 1 },
                    "consideredValue": "ab",
                },
                "refuse total: 'ab', it must have at most 1 character",
            ),
            (
                rawdoc! {
                    "operatorName": "pattern", "specifiedAs": { "pattern": "^A" },
                    "consideredValue": "Bob",
                },
                "refuse total: 'Bob', it must match ^A",
            ),
        ] {
            let (keys, found) = schema("total", details);
            assert_eq!(found, format!("the rules of this collection {said}"));
            assert_eq!(keys, ["total"]);
        }
        let city = rawdoc! { "operatorName": "properties", "propertiesNotSatisfied": [{
            "propertyName": "city",
            "details": [{
                "operatorName": "bsonType", "specifiedAs": { "bsonType": "string" }, "consideredValue": 5,
            }],
        }] };
        assert_eq!(
            schema("address", city),
            (
                vec!["address.city".into()],
                "the rules of this collection refuse address.city: 5, it must be of type string"
                    .into()
            )
        );
        let without = rawdoc! { "operatorName": "required", "missingProperties": ["city"] };
        assert_eq!(
            schema("address", without),
            (
                vec!["address.city".into()],
                "the rules of this collection need the key address.city".into()
            )
        );
    }

    #[test]
    fn a_rule_written_as_a_filter_is_said_the_same_way() {
        let least = |key: &str| {
            rawdoc! {
                "operatorName": "$gte",
                "specifiedAs": { CString::try_from(key).unwrap(): { "$gte": 0 } },
                "reason": "comparison failed", "consideredValue": -5,
            }
        };
        let said = "the rules of this collection refuse total: -5, it must be 0 or more";
        assert_eq!(rule(least("total")), (vec!["total".into()], said.into()));
        let both = rawdoc! { "operatorName": "$and", "clausesNotSatisfied": [
            { "index": 0, "details": least("total") },
            { "index": 1, "details": least("a.b") },
        ] };
        assert_eq!(
            rule(both),
            (
                vec!["total".into(), "a.b".into()],
                format!("{said} (and 1 more)")
            )
        );
    }

    #[test]
    fn a_rule_without_words_is_told_as_the_server_does() {
        let or = rawdoc! { "operatorName": "$or", "clausesNotSatisfied": [{ "index": 0 }] };
        assert_eq!(
            rule(or).1,
            "the rules of this collection refuse it: {operatorName: '$or', clausesNotSatisfied: \
             [{index: 0}]}"
        );
        let long = rawdoc! { "operatorName": "$expr", "of": "x".repeat(900) };
        assert_eq!(rule(long).1.chars().count(), 40 + 301);
        // An answer without its account.
        let bare = of(&rawdoc! { "code": 121, "errmsg": "Document failed validation" });
        assert_eq!(bare.said, "Document failed validation");
    }

    #[test]
    fn only_what_passes_is_worth_another_try() {
        let label = "TransientTransactionError";
        for (code, labels, busy) in [
            (112, vec![], true),
            (24, vec![label], true),
            (24, vec![], false),
            (251, vec![label], false),
            (13, vec![], false),
        ] {
            let answer = rawdoc! {
                "ok": 0.0, "code": code, "errmsg": "Not now.", "errorLabels": RawArrayBuf::from_iter(labels),
            };
            let refusal = of_command(&Refusal::of(&answer).unwrap());
            assert_eq!(
                (refusal.busy, refusal.said.as_str()),
                (busy, "Not now"),
                "{code}"
            );
        }
        let noise = "Plan executor error during delete :: caused by :: ";
        let large = of(&rawdoc! { "code": 10334, "errmsg": format!("{noise}too large") });
        assert_eq!((large.busy, large.said.as_str()), (false, "too large"));
    }
}
