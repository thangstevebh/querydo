//! A change of many documents as the user types it: an object of update operators, or a list of the
//! stages that the server takes in an update. What the server would refuse, or what would do more
//! than the user can mean, is refused at its place in the text.

use std::ops::Range;

use bson::{RawBson, RawDocument};
use qd_core::{BulkChange, BulkWork, ChangeProblem, DocumentBytes, TextProblem, TextProblemKind};

use crate::edit::{ID, named, push_document};
use crate::notation::typed::push_items;
use crate::notation::{Entry, Node, Tree, change};
use crate::stages::near;

pub(crate) const OPERATORS: [&str; 14] = [
    "$addToSet",
    "$bit",
    "$currentDate",
    "$inc",
    "$max",
    "$min",
    "$mul",
    "$pop",
    "$pull",
    "$pullAll",
    "$push",
    "$rename",
    "$set",
    "$unset",
];

/// Three, and the other name that each of them has.
pub(crate) const STAGES: [&str; 6] = [
    "$addFields",
    "$project",
    "$replaceRoot",
    "$replaceWith",
    "$set",
    "$unset",
];

/// What is no operator, and what to use for it.
const MEANT: [(&str, &str); 8] = [
    ("$add", "To add to a number, use $inc."),
    ("$append", "To add to an array, use $push."),
    ("$delete", "To remove keys, use $unset."),
    ("$multiply", "To multiply a number, use $mul."),
    ("$pushAll", "To add to an array, use $push."),
    ("$remove", "To remove keys, use $unset."),
    (
        "$setOnInsert",
        "It is for new documents, and this changes those that are there.",
    ),
    (
        "$subtract",
        "To take from a number, use $inc with a number below 0.",
    ),
];

/// The keys of a pointer to another document, the only ones of a value that begin with `$`.
const POINTER: [&str; 3] = ["$ref", "$id", "$db"];

const NOTHING: &str = "Name a key to change, as in {$set: {status: 'paid'}}.";

type Checked<T = ()> = Result<T, ChangeProblem>;

pub(crate) fn read(text: &str) -> Checked<BulkChange> {
    let Some(node) = change(text).map_err(|problem| of_text(text, problem))? else {
        return Err(nothing(0..text.len()));
    };
    let stages = match &node.tree {
        Tree::Object(entries) => {
            operators(text, &node, entries)?;
            false
        }
        Tree::Array(items) => {
            pipeline(&node, items)?;
            true
        }
        // `{$oid: …}`, which is a value.
        Tree::Value(_) => {
            let said = "A change names keys, as in {$set: {status: 'paid'}}.";
            return Err(problem(node.at, said));
        }
    };
    let update = match node.to_bson() {
        RawBson::Array(stages) => stages.as_bytes().to_vec(),
        RawBson::Document(operators) => operators.into_bytes(),
        _ => Vec::new(),
    };
    Ok(BulkChange {
        update: DocumentBytes(update),
        stages,
    })
}

/// The command as it is typed in `mongosh`.
pub(crate) fn text(collection: &str, filter: Option<&DocumentBytes>, work: &BulkWork) -> String {
    let mut out = named(collection);
    let push_filter = |out: &mut String| match filter {
        Some(filter) => push_document(out, &filter.0),
        None => out.push_str("{}"),
    };
    match work {
        BulkWork::Update(change) => {
            out.push_str(".updateMany(\n  ");
            push_filter(&mut out);
            out.push_str(",\n  ");
            match change.stages {
                true => {
                    let stages = RawDocument::from_bytes(&change.update.0).into_iter();
                    let stages = stages.flat_map(RawDocument::iter_elements);
                    push_items(&mut out, stages.map_while(Result::ok), 0);
                }
                false => push_document(&mut out, &change.update.0),
            }
        }
        BulkWork::Delete => {
            out.push_str(".deleteMany(");
            if filter.is_some() {
                out.push_str("\n  ");
            }
            push_filter(&mut out);
        }
    }
    out.push(')');
    out
}

fn problem(at: Range<usize>, said: impl Into<String>) -> ChangeProblem {
    ChangeProblem {
        at,
        empty: false,
        said: said.into(),
    }
}

fn nothing(at: Range<usize>) -> ChangeProblem {
    ChangeProblem {
        at,
        empty: true,
        said: NOTHING.into(),
    }
}

fn of_text(text: &str, found: TextProblem) -> ChangeProblem {
    let (line, _) = found.place(text);
    let said = match &found.kind {
        TextProblemKind::Syntax(message) => message.clone(),
        TextProblemKind::Stage(kind) => kind.to_string(),
    };
    problem(found.at, format!("Line {line}: {said}."))
}

fn operators(text: &str, node: &Node, entries: &[Entry]) -> Checked {
    let Some(first) = entries.first() else {
        return Err(nothing(node.at.clone()));
    };
    if let Some(key) = entries.iter().find(|entry| !entry.key.starts_with('$')) {
        let at = key.key_at.clone();
        let said = match first.key.starts_with('$') {
            false => format!(
                "This would replace whole documents. Put the keys in $set, as in {{$set: {}}}.",
                &text[node.at.clone()]
            ),
            true => format!("{} is a key, not an operator. Put it in $set.", key.key),
        };
        return Err(problem(at, said));
    }
    let is_empty =
        |entry: &Entry| matches!(&entry.value.tree, Tree::Object(keys) if keys.is_empty());
    let mut changed: Vec<Changed> = Vec::new();
    for entry in entries {
        let operator = entry.key.as_str();
        if !OPERATORS.contains(&operator) {
            return Err(problem(entry.key_at.clone(), no_operator(operator)));
        }
        let at = entry.value.at.clone();
        let Tree::Object(keys) = &entry.value.tree else {
            let said = format!(
                "{operator} names keys, as in {{{operator}: {}}}.",
                example(operator)
            );
            return Err(problem(at, said));
        };
        if keys.is_empty() {
            return Err(match entries.iter().all(is_empty) {
                true => nothing(at),
                false => problem(at, format!("{operator} names no key.")),
            });
        }
        for key in keys {
            changed.push(path(operator, &key.key, key.key_at.clone())?);
            if let Some(name) = value(operator, key)? {
                changed.push(path(operator, name, key.value.at.clone())?);
            }
        }
    }
    twice(changed)
}

fn example(operator: &str) -> &'static str {
    match operator {
        "$inc" | "$mul" | "$min" | "$max" => "{total: 10}",
        "$currentDate" => "{updated_at: true}",
        "$rename" => "{phone: 'mobile'}",
        "$unset" => "{coupon: ''}",
        "$pop" => "{tags: 1}",
        "$bit" => "{flags: {or: 4}}",
        "$pullAll" => "{tags: ['old', 'sale']}",
        "$push" | "$addToSet" | "$pull" => "{tags: 'sale'}",
        _ => "{status: 'paid'}",
    }
}

fn no_operator(name: &str) -> String {
    let start = format!("{name} is not an update operator.");
    if let Some((_, instead)) = MEANT.iter().find(|(met, _)| *met == name) {
        return format!("{start} {instead}");
    }
    match near(name, &OPERATORS) {
        Some(near) => format!("{start} Did you mean {near}?"),
        None => start,
    }
}

/// A key that an operator changes.
struct Changed<'a> {
    path: &'a str,
    at: Range<usize>,
}

fn path<'a>(operator: &str, path: &'a str, at: Range<usize>) -> Checked<Changed<'a>> {
    let steps: Vec<&str> = path.split('.').collect();
    if steps[0] == ID {
        return Err(problem(at, format!("{ID} can't be changed.")));
    }
    if path.is_empty() {
        return Err(problem(at, "This key has an empty name."));
    }
    if steps.contains(&"") {
        let said = format!("The path {path} has a dot too many: it says a key inside an object.");
        return Err(problem(at, said));
    }
    for (place, step) in steps
        .iter()
        .enumerate()
        .filter(|(_, step)| step.starts_with('$'))
    {
        let of_items = matches!(*step, "$" | "$[]");
        if step.starts_with("$[") && !of_items {
            let said = "querydo can't use array filters yet. Run this update in mongosh.";
            return Err(problem(at, said));
        }
        if !of_items || place == 0 || operator == "$rename" {
            let said = format!("{operator} takes keys, and {step} is not one.");
            return Err(problem(at, said));
        }
    }
    Ok(Changed { path, at })
}

/// Checks what the operator does with the key, and gives the other key that it changes.
fn value<'a>(operator: &str, entry: &'a Entry) -> Checked<Option<&'a str>> {
    let Node { at, tree } = &entry.value;
    let wrong = |said: &str| Err(problem(at.clone(), format!("{operator} {said}")));
    match operator {
        "$inc" | "$mul" if !is_number(tree) => wrong("needs a number."),
        "$pullAll" if !matches!(tree, Tree::Array(_)) => {
            wrong("needs a list, such as ['old', 'sale'].")
        }
        "$pop" if !matches!(tree, Tree::Value(RawBson::Int32(1 | -1))) => {
            wrong("takes 1 for the last element of an array, or -1 for the first.")
        }
        "$rename" => match tree {
            Tree::Value(RawBson::String(name)) if *name == entry.key => {
                wrong("needs another name for the key.")
            }
            Tree::Value(RawBson::String(name)) => Ok(Some(name)),
            _ => wrong("needs the new name of the key in quotes."),
        },
        "$set" | "$min" | "$max" => match computed(&entry.value) {
            // The server would save the expression itself, over the value of every document.
            Some((at, name)) => Err(problem(
                at,
                format!(
                    "{operator} saves {name} as it is written. To compute a value, put the change \
                     in a list, as in [{{$set: {{total: {{$add: ['$total', 10]}}}}}}]."
                ),
            )),
            None => Ok(None),
        },
        _ => Ok(None),
    }
}

fn is_number(tree: &Tree) -> bool {
    use RawBson::{Decimal128, Double, Int32, Int64};
    matches!(
        tree,
        Tree::Value(Int32(_) | Int64(_) | Double(_) | Decimal128(_))
    )
}

fn computed(node: &Node) -> Option<(Range<usize>, &str)> {
    match &node.tree {
        Tree::Object(entries) => entries.iter().find_map(|entry| {
            let key = entry.key.as_str();
            let is_expression = key.starts_with('$') && !POINTER.contains(&key);
            match is_expression {
                true => Some((entry.key_at.clone(), key)),
                false => computed(&entry.value),
            }
        }),
        Tree::Array(items) => items.iter().find_map(computed),
        Tree::Value(_) => None,
    }
}

/// The server takes no key twice, nor one inside another.
fn twice(mut changed: Vec<Changed>) -> Checked {
    fn steps<'a>(it: &Changed<'a>) -> Vec<&'a str> {
        it.path.split('.').collect()
    }
    changed.sort_by_cached_key(|it| (steps(it), it.at.start));
    for two in changed.windows(2) {
        let [whole, inside] = two else { continue };
        if !steps(inside).starts_with(&steps(whole)) {
            continue;
        }
        let said = match whole.path == inside.path {
            true => format!("{} is changed twice.", whole.path),
            false => format!(
                "{} is changed as a whole, and {} inside it.",
                whole.path, inside.path
            ),
        };
        let second = if whole.at.start < inside.at.start {
            inside
        } else {
            whole
        };
        return Err(problem(second.at.clone(), said));
    }
    Ok(())
}

fn pipeline(node: &Node, items: &[Node]) -> Checked {
    if items.is_empty() {
        return Err(nothing(node.at.clone()));
    }
    for item in items {
        let entries = match &item.tree {
            Tree::Object(entries) => entries.as_slice(),
            _ => &[],
        };
        let [stage] = entries else {
            let said = "A stage is an object with one key, such as {$set: {status: 'paid'}}.";
            return Err(problem(item.at.clone(), said));
        };
        let name = stage.key.as_str();
        if !STAGES.contains(&name) {
            let said = match near(name, &STAGES).filter(|_| !is_stage(name)) {
                Some(near) => format!("{name} is not a stage. Did you mean {near}?"),
                None => {
                    format!("{name} can't be used in an update. Use $set, $unset or $replaceWith.")
                }
            };
            return Err(problem(stage.key_at.clone(), said));
        }
        of_stage(name, &stage.value, items.len() == 1)?;
    }
    Ok(())
}

fn is_stage(name: &str) -> bool {
    crate::READ_STAGES.contains(&name) || matches!(name, "$out" | "$merge")
}

fn of_stage(name: &str, value: &Node, alone: bool) -> Checked {
    let is_id = |key: &str| key == ID || key.strip_prefix(ID).is_some_and(|it| it.starts_with('.'));
    let id = |at: &Range<usize>| Err(problem(at.clone(), format!("{ID} can't be changed.")));
    match (name, &value.tree) {
        ("$set" | "$addFields" | "$project", Tree::Object(keys)) if keys.is_empty() => {
            Err(match alone {
                true => nothing(value.at.clone()),
                false => problem(value.at.clone(), format!("{name} names no key.")),
            })
        }
        ("$set" | "$addFields", Tree::Object(keys)) => {
            match keys.iter().find(|entry| is_id(&entry.key)) {
                Some(entry) => id(&entry.key_at),
                None => Ok(()),
            }
        }
        ("$unset", Tree::Value(RawBson::String(key))) if is_id(key) => id(&value.at),
        ("$unset", Tree::Array(keys)) => {
            let of_id =
                |key: &&Node| matches!(&key.tree, Tree::Value(RawBson::String(key)) if is_id(key));
            match keys.iter().find(of_id) {
                Some(key) => id(&key.at),
                None => Ok(()),
            }
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use bson::rawdoc;

    use super::*;

    fn said(text: &str) -> String {
        read(text).unwrap_err().said
    }

    /// The part of the text that a problem is about.
    fn place(text: &str) -> &str {
        &text[read(text).unwrap_err().at]
    }

    #[test]
    fn operators_are_read_as_the_document_they_say() {
        let change = read("{$set: {status: 'paid', 'address.city': 'Liège'}, $inc: {total: 10}}");
        let change = change.unwrap();
        assert!(!change.stages);
        let same = rawdoc! {
            "$set": { "status": "paid", "address.city": "Liège" }, "$inc": { "total": 10 },
        };
        assert_eq!(change.update.0, same.as_bytes());
        for operator in OPERATORS {
            let text = format!("{{{operator}: {}}}", example(operator));
            assert!(read(&text).is_ok(), "{text}: {}", said(&text));
        }
        for text in [
            "{$set: {a: {$ref: 'users', $id: 5}}}",
            "{$set: {'items.0.sku': 'S1', 'items.1.sku': 'S2', 'items.10': 5}}",
            "{$inc: {'items.$[].quantity': 1, 'tags.$': 2}}",
            "{$set: {a: null, ab: 1, 'a-b': 2}} // done",
            "{$unset: {a: 1, 'b.c': true}}",
        ] {
            assert!(read(text).is_ok(), "{text}: {}", said(text));
        }
    }

    #[test]
    fn stages_are_read_as_a_list() {
        let change = read("[{$set: {total: {$add: ['$total', 10]}}}, {$unset: 'coupon'}]").unwrap();
        assert!(change.stages);
        let stages = RawDocument::from_bytes(&change.update.0).unwrap();
        let first = stages.get_document("0").unwrap();
        assert_eq!(
            first,
            &*rawdoc! { "$set": { "total": { "$add": ["$total", 10] } } }
        );
        assert_eq!(
            stages.get_document("1").unwrap(),
            &*rawdoc! { "$unset": "coupon" }
        );
        for text in [
            "[{$replaceWith: {$mergeObjects: ['$$ROOT', {a: 1}]}}]",
            "[{$replaceRoot: {newRoot: '$address'}}]",
            "[{$addFields: {a: 1}}, {$project: {_id: 0, a: 1}}, {$unset: ['b', 'c._id']}]",
        ] {
            assert!(read(text).is_ok(), "{text}: {}", said(text));
        }
    }

    #[test]
    fn a_document_without_operators_is_no_change() {
        let text = "{status: 'cancelled'}";
        assert_eq!(
            said(text),
            "This would replace whole documents. Put the keys in $set, as in {$set: {status: \
             'cancelled'}}."
        );
        assert_eq!(place(text), "status");
        let text = "{$set: {a: 1}, status: 'paid'}";
        assert_eq!(
            said(text),
            "status is a key, not an operator. Put it in $set."
        );
        assert_eq!(place(text), "status");
    }

    #[test]
    fn a_text_that_changes_nothing_is_told_from_a_wrong_one() {
        for text in [
            "",
            "  // later",
            "{}",
            "{$set: {}}",
            "[]",
            "[{$set: {}}]",
            "{$set: {}, $inc: {}}",
        ] {
            let problem = read(text).unwrap_err();
            assert!(problem.empty, "{text}");
            assert_eq!(problem.said, NOTHING);
        }
        let text = "{$set: {a: 1}, $unset: {}}";
        assert_eq!(said(text), "$unset names no key.");
        assert!(!read(text).unwrap_err().empty);
        assert_eq!(said("[{$set: {}}, {$unset: 'a'}]"), "$set names no key.");
    }

    #[test]
    fn the_id_is_left_alone() {
        for text in [
            "{$set: {_id: 5}}",
            "{$unset: {'_id.a': 1}}",
            "{$rename: {_id: 'id'}}",
            "{$rename: {id: '_id'}}",
            "[{$set: {_id: 5}}]",
            "[{$addFields: {'_id.a': 5}}]",
            "[{$unset: '_id'}]",
            "[{$unset: ['a', '_id']}]",
        ] {
            assert_eq!(said(text), "_id can't be changed.", "{text}");
        }
        assert_eq!(place("{$rename: {id: '_id'}}"), "'_id'");
        assert!(read("{$set: {_ids: 5, 'a._id': 6}}").is_ok());
    }

    #[test]
    fn a_name_that_is_no_operator_comes_with_the_one_that_is() {
        assert_eq!(
            said("{$add: {total: 10}}"),
            "$add is not an update operator. To add to a number, use $inc."
        );
        assert_eq!(
            said("{$sett: {a: 1}}"),
            "$sett is not an update operator. Did you mean $set?"
        );
        assert_eq!(
            said("{$frobnicate: 1}"),
            "$frobnicate is not an update operator."
        );
        assert_eq!(place("{$set: {a: 1}, $add: {b: 1}}"), "$add");
        let mut names = MEANT.map(|(name, _)| name);
        names.sort_unstable();
        assert_eq!(names, MEANT.map(|(name, _)| name));
        assert!(names.iter().all(|name| !OPERATORS.contains(name)));
    }

    #[test]
    fn a_stage_that_no_update_takes_is_refused() {
        let text = "[{$lookup: {from: 'users'}}]";
        assert_eq!(
            said(text),
            "$lookup can't be used in an update. Use $set, $unset or $replaceWith."
        );
        assert_eq!(place(text), "$lookup");
        for stage in ["$out", "$merge", "$match", "$group", "$inc"] {
            let text = format!("[{{{stage}: 'x'}}]");
            assert!(
                said(&text).starts_with(&format!("{stage} can't be used")),
                "{text}"
            );
        }
        assert_eq!(
            said("[{$sett: {a: 1}}]"),
            "$sett is not a stage. Did you mean $set?"
        );
        for text in ["[5]", "[{}]", "[{$set: {a: 1}, $unset: 'b'}]"] {
            assert!(
                said(text).starts_with("A stage is an object with one key"),
                "{text}"
            );
        }
    }

    #[test]
    fn array_filters_are_named() {
        let text = "{$set: {'items.$[x].quantity': 1}}";
        assert_eq!(
            said(text),
            "querydo can't use array filters yet. Run this update in mongosh."
        );
        assert_eq!(
            said("{$set: {$inc: 1}}"),
            "$set takes keys, and $inc is not one."
        );
        assert_eq!(
            said("{$set: {'$.a': 1}}"),
            "$set takes keys, and $ is not one."
        );
        assert_eq!(
            said("{$rename: {'a.$': 'b'}}"),
            "$rename takes keys, and $ is not one."
        );
    }

    #[test]
    fn a_value_the_operator_cannot_take_is_refused() {
        assert_eq!(said("{$inc: {total: '10'}}"), "$inc needs a number.");
        assert_eq!(said("{$mul: {total: null}}"), "$mul needs a number.");
        assert_eq!(place("{$inc: {total: '10'}}"), "'10'");
        assert!(read("{$inc: {a: 1, b: 1.5, c: Long('5'), d: Decimal128('0.1')}}").is_ok());
        assert_eq!(
            said("{$rename: {a: 5}}"),
            "$rename needs the new name of the key in quotes."
        );
        assert_eq!(
            said("{$rename: {a: 'a'}}"),
            "$rename needs another name for the key."
        );
        assert!(said("{$pullAll: {a: 5}}").starts_with("$pullAll needs a list"));
        assert!(said("{$pop: {a: 2}}").starts_with("$pop takes 1 for the last"));
        assert_eq!(
            said("{$set: 'paid'}"),
            "$set names keys, as in {$set: {status: 'paid'}}."
        );
        assert_eq!(
            said("{$inc: 5}"),
            "$inc names keys, as in {$inc: {total: 10}}."
        );
    }

    #[test]
    fn an_expression_is_not_saved_as_a_value() {
        let text = "{$set: {total: {$add: ['$total', 10]}}}";
        assert!(said(text).starts_with("$set saves $add as it is written."));
        assert_eq!(place(text), "$add");
        assert_eq!(place("{$set: {a: [{b: {$inc: 1}}]}}"), "$inc");
        // An operator of `$push` is one, and so is a condition of `$pull`.
        assert!(read("{$push: {tags: {$each: ['a'], $slice: 5}}}").is_ok());
        assert!(read("{$pull: {items: {quantity: {$lt: 1}}}}").is_ok());
    }

    #[test]
    fn no_key_is_changed_twice() {
        let text = "{$set: {status: 'paid'}, $unset: {status: ''}}";
        assert_eq!(said(text), "status is changed twice.");
        assert_eq!(
            read(text).unwrap_err().at.start,
            text.rfind("status").unwrap()
        );
        let text = "{$inc: {'address.floor': 1}, $set: {address: {}}}";
        assert_eq!(
            said(text),
            "address is changed as a whole, and address.floor inside it."
        );
        assert_eq!(place(text), "address");
        assert_eq!(
            said("{$rename: {a: 'b'}, $set: {b: 1}}"),
            "b is changed twice."
        );
        assert!(read("{$set: {'a.b': 1, 'a.c': 2, ab: 3, 'a b': 4}}").is_ok());
    }

    #[test]
    fn a_path_with_an_empty_step_is_refused() {
        assert_eq!(said("{$set: {'': 1}}"), "This key has an empty name.");
        for path in ["a..b", "a.", ".a"] {
            let said = said(&format!("{{$set: {{'{path}': 1}}}}"));
            assert!(
                said.starts_with(&format!("The path {path} has a dot too many")),
                "{said}"
            );
        }
    }

    #[test]
    fn what_cannot_be_read_says_its_line() {
        assert_eq!(
            said("{$set: {total: }}"),
            "Line 1: a value is missing before this `}`."
        );
        assert_eq!(
            said("{\n  $set: {total: 5\n}"),
            "Line 2: the `{` on line 2 is not closed."
        );
        assert_eq!(
            said("db.orders.updateMany({}, {})"),
            "Line 1: write the change alone, from `{` to `}`."
        );
        assert!(said("status").starts_with("Line 1: a change is written in braces"));
        assert_eq!(
            said("{$set: {a: 1}} 5"),
            "Line 1: nothing may follow the change."
        );
        assert_eq!(
            said("{$oid: '65a1b2c3d4e5f60718293a4b'}"),
            "A change names keys, as in {$set: {status: 'paid'}}."
        );
    }

    #[test]
    fn a_command_is_as_mongosh_takes_it() {
        let filter = DocumentBytes(rawdoc! { "status": "open" }.into_bytes());
        let update = BulkWork::Update(read("{$set: {status: 'paid'}}").unwrap());
        assert_eq!(
            text("orders", Some(&filter), &update),
            "db.orders.updateMany(\n  {status: 'open'},\n  {$set: {status: 'paid'}})"
        );
        let stages = BulkWork::Update(read("[{$unset: 'a'}, {$set: {b: '$c'}}]").unwrap());
        assert_eq!(
            text("daily-orders", None, &stages),
            "db.getCollection('daily-orders').updateMany(\n  {},\n  [{$unset: 'a'}, {$set: {b: '$c'}}])"
        );
        assert_eq!(
            text("orders", None, &BulkWork::Delete),
            "db.orders.deleteMany({})"
        );
        assert_eq!(
            text("orders", Some(&filter), &BulkWork::Delete),
            "db.orders.deleteMany(\n  {status: 'open'})"
        );
    }
}
