//! From a value to the documents whose `_id` it is. The server keeps no relations, so which
//! collection those are in is for the user to say.

use bson::RawBsonRef;
use bson::raw::RawElement;
use bson::spec::ElementType;
use qd_core::{IdFilter, MOST_IDS, NoIds};

use crate::columns::{Found, find};
use crate::notation::typed::{push_element, push_items};
use crate::value::{CUT_OFF, read};

/// The most characters of an id in a few words.
const SHORT: usize = 48;

pub(crate) fn filter(document: &[u8], path: &[String]) -> Result<IdFilter, NoIds> {
    let element = match find(document, path).ok_or(NoIds::Missing)? {
        Found::One(element) => element,
        Found::Many(elements) => {
            let values = elements.into_iter().flat_map(|element| {
                let items = items(&element);
                items.unwrap_or_else(|| vec![element])
            });
            return any_of(values.collect());
        }
    };
    if let Some(items) = items(&element) {
        return any_of(items);
    }
    if element.element_type() == ElementType::Null {
        return Err(NoIds::Null);
    }
    if !is_id(&element) {
        return Err(NoIds::NotAnId);
    }
    let mut text = String::from("{_id: ");
    push_element(&mut text, &element, 0);
    text.push('}');
    let said = format!("_id = {}", short(&element));
    Ok(IdFilter {
        text,
        said,
        many: false,
    })
}

fn any_of(values: Vec<RawElement<'_>>) -> Result<IdFilter, NoIds> {
    let ids: Vec<_> = values.into_iter().filter(is_id).collect();
    let said = match &ids[..] {
        [] => return Err(NoIds::Empty),
        [id] => format!("_id = {}", short(id)),
        ids if ids.len() > MOST_IDS => return Err(NoIds::TooMany(ids.len())),
        ids => format!("_id is one of {} values", ids.len()),
    };
    let mut text = String::from("{_id: {$in: ");
    push_items(&mut text, ids.into_iter(), 0);
    text.push_str("}}");
    Ok(IdFilter {
        text,
        said,
        many: true,
    })
}

fn items<'a>(element: &RawElement<'a>) -> Option<Vec<RawElement<'a>>> {
    match element.value() {
        Ok(RawBsonRef::Array(items)) => Some(items.iter_elements().map_while(Result::ok).collect()),
        _ => None,
    }
}

/// The server takes none of the others as an `_id`, and in a filter a pattern or an object of
/// operators would find other documents.
fn is_id(element: &RawElement<'_>) -> bool {
    read(element, |value| match value {
        RawBsonRef::Null
        | RawBsonRef::Undefined
        | RawBsonRef::Array(_)
        | RawBsonRef::RegularExpression(_) => false,
        RawBsonRef::Document(object) => {
            let first = object.iter_elements().next();
            !matches!(first, Some(Ok(it)) if it.key().as_str().starts_with('$'))
        }
        _ => true,
    })
}

fn short(id: &RawElement<'_>) -> String {
    if let Ok(RawBsonRef::ObjectId(id)) = id.value() {
        let hex = id.to_hex();
        return format!(
            "ObjectId('{}{CUT_OFF}{}')",
            &hex[..4],
            &hex[hex.len() - 4..]
        );
    }
    let mut text = String::new();
    push_element(&mut text, id, 0);
    if let Some((at, _)) = text.char_indices().nth(SHORT) {
        text.truncate(at);
        text.push_str(CUT_OFF);
    }
    text
}

#[cfg(test)]
mod tests {
    use bson::oid::ObjectId;
    use bson::{Bson, Document, Regex, doc};

    use super::*;

    fn asked(document: &Document, path: &str) -> Result<IdFilter, NoIds> {
        let path: Vec<String> = path.split('.').map(str::to_owned).collect();
        filter(&document.to_vec().unwrap(), &path)
    }

    fn text(document: &Document, path: &str) -> String {
        let found = asked(document, path).unwrap();
        let read = crate::notation::filter(&found.text);
        assert!(read.is_ok(), "{}", found.text);
        found.text
    }

    fn id(last: u8) -> ObjectId {
        let mut bytes = [0; 12];
        (bytes[0], bytes[11]) = (0x65, last);
        ObjectId::from_bytes(bytes)
    }

    fn regex() -> Bson {
        Bson::RegularExpression(Regex {
            pattern: "^a".try_into().unwrap(),
            options: "".try_into().unwrap(),
        })
    }

    #[test]
    fn one_value_is_the_id_of_one_document() {
        let sale = doc! {
            "customer_id": id(0x19), "code": "it's", "n": 7_i64,
            "of": { "shop": "a", "n": 1 }, "ship": { "to": id(2) }, "none": {},
        };
        let found = asked(&sale, "customer_id").unwrap();
        assert_eq!(found.text, "{_id: ObjectId('650000000000000000000019')}");
        assert_eq!(found.said, "_id = ObjectId('6500…0019')");
        assert!(!found.many);
        assert_eq!(text(&sale, "code"), r"{_id: 'it\'s'}");
        assert_eq!(text(&sale, "n"), "{_id: NumberLong('7')}");
        assert_eq!(text(&sale, "of"), "{_id: {shop: 'a', n: 1}}");
        assert_eq!(text(&sale, "none"), "{_id: {}}");
        assert_eq!(
            text(&sale, "ship.to"),
            "{_id: ObjectId('650000000000000000000002')}"
        );
    }

    #[test]
    fn an_array_is_the_ids_of_several() {
        let sale = doc! {
            "coupon_ids": [id(1), Bson::Null, id(2), regex()],
            "one": ["SUMMER"],
            "items": [
                { "product_id": 1 }, { "sku": "x" }, { "product_id": 2 },
                { "product_id": [3, 4] },
            ],
        };
        let found = asked(&sale, "coupon_ids").unwrap();
        assert_eq!(
            found.text,
            "{_id: {$in: [ObjectId('650000000000000000000001'), \
             ObjectId('650000000000000000000002')]}}"
        );
        assert_eq!(found.said, "_id is one of 2 values");
        assert!(found.many);
        let found = asked(&sale, "one").unwrap();
        assert_eq!(found.text, "{_id: {$in: ['SUMMER']}}");
        assert_eq!(found.said, "_id = 'SUMMER'");
        assert_eq!(
            text(&sale, "items.product_id"),
            "{_id: {$in: [1, 2, 3, 4]}}"
        );
    }

    #[test]
    fn a_long_array_is_not_followed() {
        let of = |count: usize| {
            let ids: Vec<i32> = (0..count as i32).collect();
            asked(&doc! { "ids": ids }, "ids")
        };
        let most = of(MOST_IDS).unwrap();
        assert_eq!(most.said, "_id is one of 1000 values");
        assert!(crate::notation::filter(&most.text).is_ok());
        assert_eq!(of(MOST_IDS + 1), Err(NoIds::TooMany(1_001)));
    }

    #[test]
    fn some_values_name_no_document() {
        let sale = doc! {
            "coupon": Bson::Null, "gone": Bson::Undefined, "like": regex(),
            "ref": { "$ref": "customers", "$id": id(1) },
            "none": [], "nulls": [Bson::Null], "patterns": [regex()], "nested": [[1, 2]],
            "items": [{ "product_id": Bson::Null }], "address": { "city": "Hue" },
        };
        for (path, why) in [
            ("customer_id", NoIds::Missing),
            ("address.zip", NoIds::Missing),
            ("coupon.code", NoIds::Missing),
            ("coupon", NoIds::Null),
            ("gone", NoIds::NotAnId),
            ("like", NoIds::NotAnId),
            ("ref", NoIds::NotAnId),
            ("none", NoIds::Empty),
            ("nulls", NoIds::Empty),
            ("patterns", NoIds::Empty),
            ("nested", NoIds::Empty),
            ("items.product_id", NoIds::Empty),
        ] {
            assert_eq!(asked(&sale, path), Err(why), "{path}");
        }
        assert_eq!(
            filter(b"not a document", &["a".into()]),
            Err(NoIds::Missing)
        );
    }

    #[test]
    fn a_long_id_is_cut_in_the_few_words() {
        let sale = doc! { "note": "é".repeat(100) };
        let found = asked(&sale, "note").unwrap();
        assert_eq!(found.said, format!("_id = '{}…", "é".repeat(47)));
        assert!(found.text.contains(&"é".repeat(100)));
    }
}
