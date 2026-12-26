//! A pipeline that begins with the filter and the sort of the documents.

use qd_core::{DocumentOrder, TextEdit};

use super::layout::lay_out;
use super::typed::push_key;
use super::{Reader, filter, is_line_end, is_space};

const INDENT: &str = "\n  ";
/// A filter that fits stays on the line of its stage.
const WIDTH: usize = 72;

/// Puts `$match` and `$sort` before the stages of `text`, which stay as they are. `None` when the
/// filter cannot be read or keeps every document.
pub(crate) fn start(text: &str, conditions: &str, order: &[DocumentOrder]) -> Option<TextEdit> {
    let mut stages = format!("{INDENT}{{$match: {}}},", object(conditions)?);
    if !order.is_empty() {
        stages.push_str(INDENT);
        stages.push_str("{$sort: {");
        for (at, key) in order.iter().enumerate() {
            if at > 0 {
                stages.push_str(", ");
            }
            push_key(&mut stages, &key.path.join("."));
            stages.push_str(if key.descending { ": -1" } else { ": 1" });
        }
        stages.push_str("}},");
    }
    let mut reader = Reader::new(text);
    let opened = reader.blank().is_ok() && reader.eat('[');
    let start = if opened { reader.at } else { 0 };
    let rest = &text[start..];
    if rest.trim_matches(|c| is_space(c) || c == ']').is_empty() {
        // The next stage goes on the empty line.
        stages.push_str(INDENT);
        let cursor = stages.len() + usize::from(!opened);
        stages.push_str("\n]");
        return Some(TextEdit {
            replace: start..text.len(),
            text: if opened { stages } else { format!("[{stages}") },
            cursor,
        });
    }
    // In the last stage put in, for Run to Stage.
    let cursor = stages.len() - 1 + usize::from(!opened);
    let gap = rest.len()
        - rest
            .trim_start_matches(|c| is_space(c) && !is_line_end(c))
            .len();
    let mut replace = start..start;
    if !rest[gap..].starts_with(is_line_end) {
        stages.push_str(INDENT);
        replace.end += gap;
    }
    Some(TextEdit {
        replace,
        text: if opened { stages } else { format!("[{stages}") },
        cursor,
    })
}

/// The one object of a filter, on one line when it fits.
fn object(conditions: &str) -> Option<String> {
    let root = filter(conditions).ok()?.root?;
    if root.entries.is_empty() {
        return None;
    }
    Some(fitted(conditions).unwrap_or_else(|| conditions[root.at].replace('\n', INDENT)))
}

/// The object `text` holds, for a place between the brackets of a pipeline: on one line when it
/// fits. `None` when it cannot be laid out.
pub(super) fn fitted(text: &str) -> Option<String> {
    let laid = |lines| {
        let laid = lay_out(text, lines)?;
        Some(laid.text[laid.object].to_owned())
    };
    let line = laid(false).filter(|line| line.chars().count() <= WIDTH);
    let object = line.or_else(|| laid(true))?;
    Some(object.replace('\n', INDENT))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notation::pipeline;

    fn order(keys: &[(&[&str], bool)]) -> Vec<DocumentOrder> {
        let keys = keys.iter().map(|(path, descending)| DocumentOrder {
            path: path.iter().map(|name| (*name).to_owned()).collect(),
            descending: *descending,
        });
        keys.collect()
    }

    /// The text after the edit, with `|` where the cursor goes.
    fn started(text: &str, conditions: &str, by: &[DocumentOrder]) -> String {
        let edit = start(text, conditions, by).unwrap();
        let mut put = edit.text;
        put.insert(edit.cursor, '|');
        let mut text = text.to_owned();
        text.replace_range(edit.replace, &put);
        text
    }

    #[test]
    fn the_stages_go_before_those_there() {
        let by = order(&[(&["total"], true), (&["address", "city"], false)]);
        let found = started(
            "[\n  {$group: {_id: '$status'}}, // by status\n]",
            "{status: 'paid'}",
            &by,
        );
        assert_eq!(
            found,
            "[\n  {$match: {status: 'paid'}},\n  {$sort: {total: -1, 'address.city': 1}}|,\n  \
             {$group: {_id: '$status'}}, // by status\n]"
        );
        for (text, after) in [
            ("[{$limit: 5}]", "[\n  {$match: {a: 1}}|,\n  {$limit: 5}]"),
            (
                "// all\n[  {$limit: 5}]",
                "// all\n[\n  {$match: {a: 1}}|,\n  {$limit: 5}]",
            ),
            (
                "[ // first\n  {$limit: 5}\n]",
                "[\n  {$match: {a: 1}}|,\n  // first\n  {$limit: 5}\n]",
            ),
            // What cannot be read stays too, and so does what is wrong with it.
            ("[{$g", "[\n  {$match: {a: 1}}|,\n  {$g"),
            ("{$limit: 5}", "[\n  {$match: {a: 1}}|,\n  {$limit: 5}"),
        ] {
            assert_eq!(started(text, "{a: 1}", &[]), after);
        }
    }

    #[test]
    fn a_blank_pipeline_has_a_line_for_the_next_stage() {
        for text in ["", "[]", "[\n  \n]", " \n[\n", "  "] {
            let found = started(text, "{a: 1}", &[]);
            let found = found.trim_start();
            assert_eq!(found, "[\n  {$match: {a: 1}},\n  |\n]", "{text:?}");
        }
    }

    #[test]
    fn the_filter_keeps_what_it_says() {
        let put = |conditions: &str| {
            let text = started("[]", conditions, &[]).replace('|', "");
            let read = pipeline(&text);
            assert_eq!(read.problem, None, "{text}");
            assert_eq!(read.stages.len(), 1);
            let end = text.rfind("},\n").unwrap();
            text["[\n  {$match: ".len()..end].to_owned()
        };
        assert_eq!(put("{\n  a: 1,\n  b: 2\n}"), "{a: 1, b: 2}");
        assert_eq!(
            put("{a: ObjectId('650000000000000000007919')}"),
            "{a: ObjectId('650000000000000000007919')}"
        );
        // Around the object, a comment is not of the filter.
        assert_eq!(put("// paid\n{a: 1 /* one */} // x"), "{a: 1 /* one */}");
        // One that cannot be moved.
        assert_eq!(put("{a: /* one */ 1}"), "{a: /* one */ 1}");
        assert_eq!(put("{a: // one\n 1}"), "{a: // one\n   1}");
        let long = "{status: 'paid', 'address.city': {$in: ['Hanoi', 'Hue', 'Da Nang']}, total: {$gte: 100}}";
        assert_eq!(
            put(long),
            "{\n    status: 'paid',\n    'address.city': {$in: ['Hanoi', 'Hue', 'Da Nang']},\n    \
             total: {$gte: 100}\n  }"
        );
    }

    #[test]
    fn no_filter_starts_nothing() {
        for conditions in ["", "{}", "// all", "{a: }", "{a: 1"] {
            assert_eq!(start("[]", conditions, &[]), None, "{conditions}");
        }
    }
}
