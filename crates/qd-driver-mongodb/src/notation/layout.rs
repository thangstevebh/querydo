//! A filter with its white space arranged again: a condition a line, or all of it on one line. What
//! the user wrote stays: the order, how a value is written, the comments.

use std::ops::Range;

use qd_core::LaidOut;

use super::{Entry, Node, Tree, filter, is_line_end, is_space};

/// Where a value that fits stays on one line.
const WIDTH: usize = 72;
const INDENT: usize = 2;

/// `None` for a text that cannot be read, that holds no object, or that would not mean the same.
pub(crate) fn lay_out(text: &str, lines: bool) -> Option<LaidOut> {
    let filter = filter(text).ok()?;
    let root = filter.root?;
    let mut reader = Reader {
        text,
        comments: &filter.comments,
        taken: 0,
    };
    let (above, _) = reader.notes(0..root.at.start, false);
    let part = reader.object(&root.entries, &root.at)?;
    let (after, beside) = reader.notes(root.at.end..text.len(), true);
    // One between a key and its value, or inside `ObjectId(…)`, has no place here.
    if reader.taken < filter.comments.len() {
        return None;
    }
    let mut out = String::new();
    if !lines {
        for note in above {
            out.push_str(&on_one_line(note)?);
            out.push(' ');
        }
        let start = out.len();
        out.push_str(&flat(&part, true)?);
        let object = start..out.len();
        for note in beside.into_iter().chain(after) {
            out.push(' ');
            out.push_str(&on_one_line(note)?);
        }
        return Some(LaidOut { text: out, object });
    }
    for note in above {
        out.push_str(note);
        out.push('\n');
    }
    let start = out.len();
    write(&part, 0, 0, true, &mut out);
    let object = start..out.len();
    for note in beside {
        out.push(' ');
        out.push_str(note);
    }
    for note in after {
        out.push('\n');
        out.push_str(note);
    }
    Some(LaidOut { text: out, object })
}

enum Part<'a> {
    Text(&'a str),
    List {
        brackets: (char, char),
        items: Vec<Item<'a>>,
        /// Comments after the last item.
        end: Vec<&'a str>,
    },
}

struct Item<'a> {
    /// Comments on lines of their own.
    above: Vec<&'a str>,
    key: Option<&'a str>,
    value: Part<'a>,
    /// Comments on its line, after it.
    beside: Vec<&'a str>,
}

struct Reader<'a> {
    text: &'a str,
    comments: &'a [Range<usize>],
    /// How many of `comments` have their place.
    taken: usize,
}

impl<'a> Reader<'a> {
    /// The comments in `range`: those that begin on a line of their own, and before them those on
    /// the line `range` begins in, when something stands there.
    fn notes(&mut self, range: Range<usize>, after_item: bool) -> (Vec<&'a str>, Vec<&'a str>) {
        let (mut own, mut beside) = (Vec::new(), Vec::new());
        while let Some(at) = self.comments.get(self.taken) {
            if at.start < range.start || range.end < at.end {
                break;
            }
            let note = self.text[at.clone()].trim_end_matches(is_space);
            let same_line = !self.text[range.start..at.start].contains(is_line_end);
            match after_item && same_line {
                true => beside.push(note),
                false => own.push(note),
            }
            self.taken += 1;
        }
        (own, beside)
    }

    fn part(&mut self, node: &Node) -> Option<Part<'a>> {
        match &node.tree {
            Tree::Object(entries) => self.object(entries, &node.at),
            Tree::Array(items) => {
                let items: Vec<_> = items.iter().map(|item| (None, item)).collect();
                self.list(('[', ']'), items, &node.at)
            }
            Tree::Value(_) => Some(Part::Text(&self.text[node.at.clone()])),
        }
    }

    fn object(&mut self, entries: &[Entry], at: &Range<usize>) -> Option<Part<'a>> {
        let items: Vec<_> = entries
            .iter()
            .map(|entry| (Some(entry.key_at.clone()), &entry.value))
            .collect();
        self.list(('{', '}'), items, at)
    }

    fn list(
        &mut self,
        brackets: (char, char),
        nodes: Vec<(Option<Range<usize>>, &Node)>,
        at: &Range<usize>,
    ) -> Option<Part<'a>> {
        let mut items: Vec<Item<'a>> = Vec::new();
        let mut from = at.start + 1;
        for (key, node) in nodes {
            let start = key.as_ref().map_or(node.at.start, |key| key.start);
            let (above, beside) = self.notes(from..start, !items.is_empty());
            if let Some(last) = items.last_mut() {
                last.beside = beside;
            }
            let taken = self.taken;
            let value = self.part(node)?;
            // A comment before the value would have been taken for one inside it.
            let first = self.comments.get(taken);
            if first.is_some_and(|first| first.start < node.at.start) {
                return None;
            }
            items.push(Item {
                above,
                key: key.map(|key| &self.text[key]),
                value,
                beside: Vec::new(),
            });
            from = node.at.end;
        }
        let (end, beside) = self.notes(from..at.end - 1, !items.is_empty());
        if let Some(last) = items.last_mut() {
            last.beside = beside;
        }
        Some(Part::List {
            brackets,
            items,
            end,
        })
    }
}

/// A comment that may be followed by more on its line.
fn on_one_line(note: &str) -> Option<String> {
    if let Some(said) = note.strip_prefix("//") {
        return (!said.contains("*/")).then(|| format!("/* {} */", said.trim()));
    }
    let words: Vec<&str> = note.split(is_line_end).map(str::trim).collect();
    Some(words.join(" "))
}

/// On one line; `None` for what cannot be. With `notes` a comment to the end of a line becomes one
/// that ends before it.
fn flat(part: &Part<'_>, notes: bool) -> Option<String> {
    let note = |note: &str| match notes {
        true => on_one_line(note),
        false => {
            let stays = note.starts_with("/*") && !note.contains(is_line_end);
            stays.then(|| note.to_owned())
        }
    };
    let (brackets, items, end) = match part {
        // A `\` at the end of a line goes on with the text on the next.
        Part::Text(text) => return (!text.contains(is_line_end)).then(|| (*text).to_owned()),
        Part::List {
            brackets,
            items,
            end,
        } => (brackets, items, end),
    };
    let mut words: Vec<String> = Vec::new();
    for (at, item) in items.iter().enumerate() {
        for above in &item.above {
            words.push(note(above)?);
        }
        let mut said = item.key.map(|key| format!("{key}: ")).unwrap_or_default();
        said.push_str(&flat(&item.value, notes)?);
        if at + 1 < items.len() {
            said.push(',');
        }
        words.push(said);
        for beside in &item.beside {
            words.push(note(beside)?);
        }
    }
    for end in end {
        words.push(note(end)?);
    }
    Some(format!("{}{}{}", brackets.0, words.join(" "), brackets.1))
}

/// Whether `part` goes on several lines when it begins at `column`. A list of objects is a list of
/// conditions: one a line, however short.
fn breaks(part: &Part<'_>, column: usize, top: bool) -> bool {
    let Part::List { items, end, .. } = part else {
        return false;
    };
    if items.is_empty() && end.is_empty() {
        return false;
    }
    let is_object =
        |item: &Item<'_>| matches!(item.value, Part::List { brackets, .. } if brackets.0 == '{');
    let conditions = !items.is_empty()
        && items
            .iter()
            .all(|item| item.key.is_none() && is_object(item));
    let fits = |said: String| column + said.chars().count() < WIDTH;
    top || conditions || !flat(part, false).is_some_and(fits)
}

/// `part` written from `column` of a line indented by `indent`.
fn write(part: &Part<'_>, indent: usize, column: usize, top: bool, out: &mut String) {
    let (brackets, items, end) = match part {
        Part::Text(text) => return out.push_str(text),
        Part::List {
            brackets,
            items,
            end,
        } => (brackets, items, end),
    };
    if !breaks(part, column, top)
        && let Some(said) = flat(part, false)
    {
        return out.push_str(&said);
    }
    if let [item] = items.as_slice()
        && !top
        && item.above.is_empty()
        && item.beside.is_empty()
        && end.is_empty()
        && let Some(key) = item.key
    {
        // A group of one key holds its list: `{$or: [` … `]}`.
        let head = format!("{{{key}: ");
        let at = column + head.chars().count();
        if breaks(&item.value, at, false) {
            out.push_str(&head);
            write(&item.value, indent, at, false, out);
            out.push('}');
            return;
        }
    }
    let inner = indent + INDENT;
    let line = |out: &mut String, indent: usize| {
        out.push('\n');
        out.push_str(&" ".repeat(indent));
    };
    out.push(brackets.0);
    for (at, item) in items.iter().enumerate() {
        for note in &item.above {
            line(out, inner);
            out.push_str(note);
        }
        line(out, inner);
        let key = item.key.map(|key| format!("{key}: ")).unwrap_or_default();
        out.push_str(&key);
        write(&item.value, inner, inner + key.chars().count(), false, out);
        if at + 1 < items.len() {
            out.push(',');
        }
        for note in &item.beside {
            out.push(' ');
            out.push_str(note);
        }
    }
    for note in end {
        line(out, inner);
        out.push_str(note);
    }
    line(out, indent);
    out.push(brackets.1);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> String {
        let laid = lay_out(text, true).unwrap_or_else(|| panic!("not laid out: {text}"));
        let object = &laid.text[laid.object.clone()];
        assert!(object.starts_with('{') && object.ends_with('}'), "{object}");
        laid.text
    }

    fn line(text: &str) -> String {
        let laid = lay_out(text, false).unwrap_or_else(|| panic!("not on a line: {text}"));
        let object = &laid.text[laid.object.clone()];
        assert!(object.starts_with('{') && object.ends_with('}'), "{object}");
        assert!(!laid.text.contains('\n'));
        laid.text
    }

    #[test]
    fn each_condition_is_a_line() {
        let text = "{status:'paid','address.city' : \"Hanoi\",total:{$gte:400,}}";
        assert_eq!(
            lines(text),
            "{\n  status: 'paid',\n  'address.city': \"Hanoi\",\n  total: {$gte: 400}\n}"
        );
        assert_eq!(
            line(text),
            "{status: 'paid', 'address.city': \"Hanoi\", total: {$gte: 400}}"
        );
        assert_eq!(lines(" {} "), "{}");
        assert_eq!(line("{\n}"), "{}");
    }

    #[test]
    fn a_group_of_one_key_holds_its_list() {
        let text = "{$or: [{status: 'paid'}, {$and: [{total: {$gt: 1}}, {number: 5}]}], n: []}";
        assert_eq!(
            lines(text),
            "\
{
  $or: [
    {status: 'paid'},
    {$and: [{total: {$gt: 1}}, {number: 5}]}
  ],
  n: []
}"
        );
        let long = "x".repeat(50);
        let text = format!("{{$or: [{{$and: [{{total: '{long}'}}, {{number: 5}}]}}]}}");
        assert_eq!(
            lines(&text),
            format!(
                "\
{{
  $or: [
    {{$and: [
      {{total: '{long}'}},
      {{number: 5}}
    ]}}
  ]
}}"
            )
        );
    }

    #[test]
    fn what_does_not_fit_goes_on_lines_of_its_own() {
        let ids: Vec<_> = (0..3)
            .map(|n| format!("ObjectId('65000000000000000000000{n}')"))
            .collect();
        let text = format!("{{customer_id: {{$in: [{}]}}}}", ids.join(", "));
        assert_eq!(
            lines(&text),
            format!(
                "{{\n  customer_id: {{$in: [\n    {}\n  ]}}\n}}",
                ids.join(",\n    ")
            )
        );
        assert_eq!(line(&lines(&text)), text);
    }

    #[test]
    fn values_stay_as_they_are_written() {
        for value in [
            "+5",
            "1.50",
            "1e3",
            "NumberDecimal( '84.190' )",
            "new Date(1)",
            "/a{2} b/i",
            "'it\\'s {a: 1} // no comment'",
            "{$oid: '650000000000000000007919'}",
            "\"día 😀\"",
        ] {
            let text = format!("{{a: {value}}}");
            assert_eq!(line(&text), text);
            assert_eq!(lines(&text), format!("{{\n  a: {value}\n}}"));
        }
    }

    #[test]
    fn comments_keep_their_place() {
        let text = "\
// the paid ones
{
  // of Hanoi
  status: 'paid', // not sent
  /* at
     least */
  total: {$gte: 400} /* VND */
  // nothing else
} // end
// really";
        assert_eq!(lines(text), text);
        assert_eq!(
            line(text),
            "/* the paid ones */ {/* of Hanoi */ status: 'paid', /* not sent */ \
             /* at least */ total: {$gte: 400} /* VND */ /* nothing else */} /* end */ /* really */"
        );
        assert_eq!(lines("{// nothing\n}"), "{\n  // nothing\n}");
        // One inside a value opens it.
        assert_eq!(
            lines("{a: {$gte: 1, // from\n $lt: 5}}"),
            "{\n  a: {\n    $gte: 1, // from\n    $lt: 5\n  }\n}"
        );
        assert_eq!(
            lines("{a: {$in: [1, /* two */ 2]}}"),
            "{\n  a: {$in: [1, /* two */ 2]}\n}"
        );
    }

    #[test]
    fn a_text_that_would_change_is_left_alone() {
        for text in [
            "",
            "// only words",
            "{a: 1",
            "[1]",
            "{a: 1} b",
            "{a: /* one */ 1}",
            "{a /* b */: 1}",
            "{a: ObjectId(/* c */ '650000000000000000007919')}",
            "{a: 1, b: /* c */ {d: 1}}",
        ] {
            assert_eq!(lay_out(text, true), None, "{text}");
            assert_eq!(lay_out(text, false), None, "{text}");
        }
        // This comment cannot end sooner, and this text goes on over the line.
        for text in ["{a: 1 // b */ c\n}", "{a: 'x\\\ny'}"] {
            assert_eq!(lay_out(text, false), None, "{text}");
            assert!(lay_out(text, true).is_some(), "{text}");
        }
    }

    #[test]
    fn it_means_the_same_and_is_laid_out_once() {
        for text in [
            "{status:'paid',$or:[{a:1},{b:{$in:[1,2,3]}}],c:{d:{e:[{f:1}]}}}",
            "{a: {$gte: ISODate('2026-12-24T01:02:03Z'), $lt: ISODate('2027-01-24T01:02:03Z'), $ne: 5}}",
            "{a: 1, // one\n b: [[1, 2], [3]], /* c */ c: /x/}",
        ] {
            let read = |text: &str| {
                let root = filter(text).unwrap().root.unwrap();
                super::super::document(&root.entries)
            };
            let (long, short) = (lines(text), line(text));
            assert_eq!(read(&long), read(text));
            assert_eq!(read(&short), read(text));
            assert_eq!(lines(&long), long);
            assert_eq!(line(&short), short);
        }
    }
}
