//! Which views read a collection.

use bson::{RawBsonRef, RawDocument};
use qd_core::{DocumentBatch, ViewsOn};

/// More levels than a document can have are not looked into.
const MOST_LEVELS: usize = 200;

/// The name of a view, what it is on, and its stages.
struct View<'a> {
    name: &'a str,
    on: &'a str,
    /// The others that its stages read.
    beside: Vec<&'a str>,
    /// It has documents to show even when there are none in what it is on.
    more: bool,
}

/// Those among `answers`, which are about all collections of one database.
pub(crate) fn on(collection: &str, answers: &[DocumentBatch]) -> ViewsOn {
    let entries = answers.iter().flat_map(DocumentBatch::iter);
    let views: Vec<View<'_>> = entries.filter_map(view).collect();
    let mut emptied = vec![collection];
    let mut reading: Vec<&str> = Vec::new();
    // A view on a view may come before it in the list.
    loop {
        let before = (emptied.len(), reading.len());
        for view in &views {
            if view.name == collection || emptied.contains(&view.name) {
                continue;
            }
            let empty = emptied.contains(&view.on) && !view.more;
            if empty {
                reading.retain(|name| *name != view.name);
                emptied.push(view.name);
                continue;
            }
            let gone = |name: &&str| emptied.contains(name) || reading.contains(name);
            if !reading.contains(&view.name) && (gone(&view.on) || view.beside.iter().any(gone)) {
                reading.push(view.name);
            }
        }
        if before == (emptied.len(), reading.len()) {
            break;
        }
    }
    let sorted = |names: &[&str]| {
        let mut names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        names.sort();
        names
    };
    ViewsOn {
        emptied: sorted(&emptied[1..]),
        reading: sorted(&reading),
    }
}

fn view(entry: &[u8]) -> Option<View<'_>> {
    let entry = RawDocument::from_bytes(entry).ok()?;
    let options = entry.get_document("options").ok()?;
    let mut view = View {
        name: entry.get_str("name").ok()?,
        on: options.get_str("viewOn").ok()?,
        beside: Vec::new(),
        more: false,
    };
    for stage in options
        .get_array("pipeline")
        .into_iter()
        .flatten()
        .flatten()
    {
        let Some(stage) = stage.as_document() else {
            continue;
        };
        let name = stage.iter().flatten().next().map(|(key, _)| key.as_str());
        // One adds the documents of another collection, the other makes one document of nothing.
        view.more |= matches!(name, Some("$unionWith" | "$facet"));
        beside(stage, 0, &mut view.beside);
    }
    Some(view)
}

/// The collections named by the stages in `part`, also by those of a pipeline inside a stage.
fn beside<'a>(part: &'a RawDocument, level: usize, found: &mut Vec<&'a str>) {
    if level > MOST_LEVELS {
        return;
    }
    for (key, value) in part.iter().flatten() {
        let key = key.as_str();
        match (key, value) {
            ("$unionWith", RawBsonRef::String(name)) => found.push(name),
            ("$lookup" | "$graphLookup" | "$unionWith", RawBsonRef::Document(stage)) => {
                let from = if key == "$unionWith" { "coll" } else { "from" };
                found.extend(stage.get_str(from).ok());
                beside(stage, level + 1, found);
            }
            (_, RawBsonRef::Document(inner)) => beside(inner, level + 1, found),
            (_, RawBsonRef::Array(items)) => {
                let items = items.into_iter().flatten();
                for item in items.filter_map(|item| item.as_document()) {
                    beside(item, level + 1, found);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use bson::{Bson, Document, doc};

    use super::*;
    use crate::catalog;

    fn answer(entries: &[Document]) -> DocumentBatch {
        let (mut bytes, mut at) = (Vec::new(), Vec::new());
        for entry in entries {
            let from = bytes.len() as u32;
            bytes.extend(entry.to_vec().unwrap());
            at.push(from..bytes.len() as u32);
        }
        DocumentBatch::new(bytes, at).unwrap()
    }

    fn view(name: &str, on: &str, stages: impl Into<Bson>) -> Document {
        doc! {
            "name": name, "type": "view",
            "options": { "viewOn": on, "pipeline": stages.into() }, "info": { "readOnly": true },
        }
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn views_are_found_wherever_they_name_the_collection() {
        let nothing = Vec::<Bson>::new;
        let inner = doc! { "$unionWith": { "coll": "orders", "pipeline": [] } };
        let all = [
            // Before the view that it is on.
            view("a_paid_today", "paid", nothing()),
            view(
                "paid",
                "orders",
                vec![doc! { "$match": { "status": "paid" } }],
            ),
            view(
                "with_customers",
                "orders",
                vec![doc! { "$lookup": { "from": "customers", "as": "c" } }],
            ),
            view(
                "spent",
                "customers",
                vec![doc! { "$lookup": { "from": "orders", "as": "o" } }],
            ),
            view("spent_most", "spent", nothing()),
            view(
                "tree",
                "customers",
                vec![doc! { "$graphLookup": { "from": "paid" } }],
            ),
            view("all", "returns", vec![doc! { "$unionWith": "orders" }]),
            view(
                "deep",
                "returns",
                vec![doc! { "$lookup": { "pipeline": [inner] } }],
            ),
            // These two have something to show without a single order.
            view(
                "both",
                "orders",
                vec![doc! { "$unionWith": { "coll": "returns" } }],
            ),
            view("counts", "orders", vec![doc! { "$facet": { "n": [] } }]),
            // A key and a text of this name are no collection.
            view(
                "other",
                "customers",
                vec![doc! { "$match": { "from": "orders", "orders": "$orders" } }],
            ),
            view("others", "customers", nothing()),
            doc! { "name": "orders", "type": "collection", "options": {} },
        ];
        let found = on("orders", &[answer(&all[..5]), answer(&all[5..])]);
        assert_eq!(
            found.emptied,
            names(&["a_paid_today", "paid", "with_customers"])
        );
        assert_eq!(
            found.reading,
            names(&[
                "all",
                "both",
                "counts",
                "deep",
                "spent",
                "spent_most",
                "tree"
            ])
        );
        assert_eq!(on("nothing", &[answer(&all)]), ViewsOn::default());
        // Of a view: itself is not among them.
        let on_paid = on("paid", &[answer(&all)]);
        assert_eq!(on_paid.emptied, names(&["a_paid_today"]));
        assert_eq!(on_paid.reading, names(&["tree"]));
    }

    #[test]
    fn views_on_one_another_come_to_an_end() {
        let to = |other: &str| vec![doc! { "$lookup": { "from": other } }];
        let all = [view("a", "x", to("b")), view("b", "x", to("a"))];
        assert_eq!(on("orders", &[answer(&all)]), ViewsOn::default());
        assert_eq!(on("a", &[answer(&all)]).reading, names(&["b"]));
        // Definitions that say nothing, or something else.
        let strange = [
            doc! { "name": "a", "type": "view" },
            doc! { "name": "b", "type": "view", "options": { "viewOn": 1 } },
            doc! { "name": "c", "options": { "viewOn": "orders", "pipeline": [1, "x"] } },
        ];
        assert_eq!(on("orders", &[answer(&strange)]).emptied, names(&["c"]));
    }

    #[test]
    fn a_database_goes_with_its_last_collection() {
        let orders = || {
            let uuid = bson::Binary {
                subtype: bson::spec::BinarySubtype::Uuid,
                bytes: vec![7; 16],
            };
            doc! { "name": "orders", "type": "collection", "info": { "uuid": uuid } }
        };
        let used = |all: &[Document], names_only| {
            catalog::used(&[answer(all)], names_only, "orders").unwrap()
        };
        let alone = used(&[orders()], false).unwrap();
        assert!(alone.last);
        assert_eq!(alone.found.id.0, Some([7; 16]));
        assert_eq!(alone.views, Some(ViewsOn::default()));
        // The server keeps the definitions of views after the last view is gone.
        for other in ["customers", "system.views", "system.profile"] {
            let other = doc! { "name": other, "type": "collection" };
            assert!(!used(&[other, orders()], false).unwrap().last);
        }
        let seen = used(&[doc! { "name": "orders", "type": "collection" }], true).unwrap();
        assert!(!seen.last, "there may be others");
        assert_eq!((seen.views, seen.found.id.0), (None, None));
        assert_eq!(used(&[], false), None);
    }

    #[test]
    fn a_view_of_what_is_gone_is_told_from_the_others() {
        let on_nothing = |all: &[Document], names_only| {
            let used = catalog::used(&[answer(all)], names_only, "paid").unwrap();
            used.unwrap().on_nothing
        };
        let none = Vec::<Bson>::new;
        let orders = doc! { "name": "orders", "type": "collection", "options": {}, "info": {} };
        let paid = view("paid", "orders", none());
        assert!(!on_nothing(&[orders.clone(), paid.clone()], false));
        assert!(!on_nothing(&[paid.clone(), orders.clone()], false));
        let other = doc! { "name": "orders2", "type": "collection", "options": {}, "info": {} };
        assert!(on_nothing(&[paid.clone(), other], false));
        // One on a view, whose own collection is gone: what it reads is there.
        let open = [view("paid", "open", none()), view("open", "orders", none())];
        assert!(!on_nothing(&open, false));
        // A list of what this user may see says nothing of the rest.
        assert!(!on_nothing(&[paid], true));
        let itself = doc! { "name": "paid", "type": "collection", "options": {}, "info": {} };
        assert!(!on_nothing(&[itself], false), "no view");
    }
}
