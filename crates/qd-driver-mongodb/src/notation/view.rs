//! What a view is made of and what an index sets, written as `mongosh` takes them.

use bson::{RawArray, RawDocument};

use super::start::fitted;
use super::typed::{push_entries, typed};

/// A stage a line, or more lines for one that does not fit.
pub(crate) fn stages(pipeline: &RawArray) -> String {
    let mut text = "[".to_owned();
    for stage in pipeline.into_iter().map_while(Result::ok) {
        let stage = typed(&stage.into());
        text.push_str("\n  ");
        text.push_str(&fitted(&stage).unwrap_or(stage));
        text.push(',');
    }
    if text.len() > 1 {
        text.push('\n');
    }
    text.push(']');
    text
}

/// Said by the name, the keys and the mark of an index, or by none of what the user set.
const SAID: [&str; 5] = ["v", "key", "name", "ns", "unique"];

/// `sparse: true, expireAfterSeconds: 3600`.
pub(crate) fn options(index: &RawDocument) -> String {
    let set = index.iter_elements().map(Result::ok).filter(|option| {
        let name = option.as_ref().map(|option| option.key().as_str());
        name.is_none_or(|name| !SAID.contains(&name))
    });
    let mut text = String::new();
    push_entries(&mut text, set, 0);
    text[1..text.len() - 1].to_owned()
}

#[cfg(test)]
mod tests {
    use bson::{RawArrayBuf, rawdoc};

    use super::*;

    #[test]
    fn a_view_reads_a_stage_a_line() {
        let mut pipeline = RawArrayBuf::new();
        assert_eq!(stages(&pipeline), "[]");
        pipeline.push(rawdoc! { "$match": { "status": "paid", "at.city": { "$ne": null } } });
        pipeline.push(rawdoc! { "$lookup": {
            "from": "customers", "localField": "customer_id", "foreignField": "_id",
            "pipeline": [{ "$match": { "name": "it's" } }], "as": "customer",
        } });
        pipeline.push(rawdoc! { "$limit": 5 });
        assert_eq!(
            stages(&pipeline),
            "[\n  {$match: {status: 'paid', 'at.city': {$ne: null}}},\n  {\n    $lookup: {\n      \
             from: 'customers',\n      localField: 'customer_id',\n      foreignField: '_id',\n      \
             pipeline: [\n        {$match: {name: 'it\\'s'}}\n      ],\n      as: 'customer'\n    }\n  },\n  \
             {$limit: 5},\n]"
        );
    }

    #[test]
    fn an_index_says_what_it_sets_beside_its_keys() {
        let plain = rawdoc! { "v": 2, "key": { "a": 1 }, "name": "a_1", "unique": true };
        assert_eq!(options(&plain), "");
        let set = rawdoc! {
            "v": 2, "key": { "a": 1 }, "name": "a_1", "ns": "shop.orders", "sparse": true,
            "expireAfterSeconds": 3600, "partialFilterExpression": { "a.b": { "$gt": 5 } },
            "collation": { "locale": "vi" },
        };
        assert_eq!(
            options(&set),
            "sparse: true, expireAfterSeconds: 3600, partialFilterExpression: {'a.b': {$gt: 5}}, \
             collation: {locale: 'vi'}"
        );
    }
}
