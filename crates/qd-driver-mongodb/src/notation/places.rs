//! Where the stages of a pipeline stand while it is typed. The text is read as far as it goes: a
//! stage that cannot be read has its place too, and so have those after it.

use std::ops::Range;

use super::{Reader, is_name_part, quoted_len, regex_end};

/// The items of the list `text` begins with; none when it begins with something else.
pub(super) fn places(text: &str) -> Vec<Range<usize>> {
    let mut reader = Reader::new(text);
    if reader.blank().is_err() || !reader.eat('[') {
        return Vec::new();
    }
    let mut places = Vec::new();
    // The brackets open inside the stage being read.
    let mut open: Vec<char> = Vec::new();
    let mut start = None;
    // The ends of the last word, and of the one before the last comma.
    let (mut end, mut before_comma) = (reader.at, reader.at);
    let mut last = '[';
    // A comment that is not closed takes in the rest of the text.
    while reader.blank().is_ok()
        && let Some(first) = reader.peek()
    {
        let at = reader.at;
        // No key is an object: the stage before lacks a `}`.
        if first == '{' && last == ',' && open.last() == Some(&'{') {
            places.extend(start.take().map(|start| start..before_comma));
            open.clear();
        }
        let len = match first {
            '\'' | '"' => quoted_len(reader.rest(), first),
            '/' if matches!(last, ':' | ',' | '[' | '(') => {
                regex_end(&reader.rest()[1..]).map_or(1, |end| end + 2)
            }
            c if is_name_part(c) => {
                let word = reader.rest().find(|c| !is_name_part(c));
                word.unwrap_or(reader.rest().len())
            }
            c => c.len_utf8(),
        };
        match first {
            ',' if open.is_empty() => places.extend(start.take().map(|start| start..end)),
            '}' | ']' | ')' => {
                let opener = match first {
                    '}' => '{',
                    ']' => '[',
                    _ => '(',
                };
                match open.iter().rposition(|bracket| *bracket == opener) {
                    Some(level) => open.truncate(level),
                    None if first == ']' => break,
                    None => {}
                }
            }
            _ => {
                start.get_or_insert(at);
                if matches!(first, '{' | '[' | '(') {
                    open.push(first);
                }
            }
        }
        if first == ',' {
            before_comma = end;
        }
        last = first;
        reader.at += len.max(1);
        end = reader.at;
    }
    places.extend(start.map(|start| start..end));
    places
}

#[cfg(test)]
mod tests {
    use super::super::pipeline;
    use super::*;

    fn stages(text: &str) -> Vec<&str> {
        places(text).into_iter().map(|at| &text[at]).collect()
    }

    #[test]
    fn a_stage_that_cannot_be_read_has_its_place_too() {
        for (text, found) in [
            ("", &[][..]),
            ("[", &[]),
            ("[]", &[]),
            ("{$match: {}}", &[]),
            ("db.orders.aggregate([{$match: {}}])", &[]),
            ("[{$match: {}}]", &["{$match: {}}"]),
            (
                "// all\n[ {$match: {a: 1}} , /* {$x: 1}, */ { $sort: {a: -1} }, // {\n]",
                &["{$match: {a: 1}}", "{ $sort: {a: -1} }"],
            ),
            // Being typed.
            ("[\n  {$match: {}},\n  {$g}\n]", &["{$match: {}}", "{$g}"]),
            ("[{$match: {}}, {$g", &["{$match: {}}", "{$g"]),
            (
                "[{$match: {}}, {$gr: {_id: '$sta",
                &["{$match: {}}", "{$gr: {_id: '$sta"],
            ),
            (
                "[{$match: {}}, $limit, {$out: 'x'}]",
                &["{$match: {}}", "$limit", "{$out: 'x'}"],
            ),
            // Brackets, commas and comments that are text.
            (
                "[{$match: {a: '}, {', b: /[,}]/i, c: \"]//\"}}, {$limit: 1}]",
                &[
                    "{$match: {a: '}, {', b: /[,}]/i, c: \"]//\"}}",
                    "{$limit: 1}",
                ],
            ),
            (
                "[{$match: {a: 4 / 2}}, {$limit: 1}]",
                &["{$match: {a: 4 / 2}}", "{$limit: 1}"],
            ),
            // One lacks a bracket, or has one too many.
            (
                "[\n  {$match: {a: 1},\n  {$sort: {a: 1}},\n  {$limit: 5}\n]",
                &["{$match: {a: 1}", "{$sort: {a: 1}}", "{$limit: 5}"],
            ),
            (
                "[{$match: {a: {$in: [1, 2}}, {$limit: 5}]",
                &["{$match: {a: {$in: [1, 2}}", "{$limit: 5}"],
            ),
            (
                "[{$match: {}}}, {$limit: 5}]",
                &["{$match: {}}}", "{$limit: 5}"],
            ),
            // Lists of objects inside a stage are its own.
            (
                "[{$facet: {a: [{$limit: 1}, {$skip: 1}], b: []}}, {$limit: 1}]",
                &[
                    "{$facet: {a: [{$limit: 1}, {$skip: 1}], b: []}}",
                    "{$limit: 1}",
                ],
            ),
            ("[{$limit: 1}] [{$limit: 2}]", &["{$limit: 1}"]),
            ("[{$limit: 1}, /* {$limit: 2}]", &["{$limit: 1}"]),
            ("[,, {$limit: 1},,]", &["{$limit: 1}"]),
            (
                "[{$match: {größe: 'Köln – ‘’'}}, {é",
                &["{$match: {größe: 'Köln – ‘’'}}", "{é"],
            ),
        ] {
            assert_eq!(stages(text), found, "{text}");
        }
    }

    #[test]
    fn a_pipeline_that_is_read_has_the_places_of_its_stages() {
        for text in [
            "",
            "[]",
            "[\n  {$match: {status: 'paid'}}, // paid\n  { $sort: {total: -1} },\n]",
            "[{$match: {_id: ObjectId('650000000000000000007919'), at: new Date(\"2026-01-01\")}}]",
            "[{$lookup: {from: 'b', pipeline: [{$match: {n: /^a,{/}}], as: \"c\"}}, {$limit: 5}]",
        ] {
            let read = pipeline(text);
            assert_eq!(read.problem, None, "{text}");
            let of_the_stages: Vec<_> = read.stages.iter().map(|stage| stage.at.clone()).collect();
            assert_eq!(read.places, of_the_stages, "{text}");
        }
    }

    /// Every beginning of a text is read at some key press.
    #[test]
    fn half_a_text_has_places_inside_it() {
        let text =
            "[ // x\n {$match: {'a\\'b': /[/]é/, c: ObjectId('6é')}}, /* y */ {$limit: 5}, ]";
        for end in (0..=text.len()).filter(|end| text.is_char_boundary(*end)) {
            let half = &text[..end];
            let mut after = 0;
            for at in places(half) {
                assert!(at.start >= after && at.start < at.end, "{half}");
                assert!(half.get(at.clone()).is_some(), "{half}");
                after = at.end;
            }
            let read = pipeline(half);
            assert!(read.stages.len() <= read.places.len(), "{half}");
        }
    }
}
