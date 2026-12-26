//! The JSON of the FILTER field laid out in its open box, and in one line when it closes. Only the
//! white space changes: the keys keep their order, numbers and strings their text. The field holds
//! one object: what is typed outside it is marked, and the caret of a box that opens is put in it.

use std::ops::Range;

/// Where a value that fits stays on one line.
const WIDTH: usize = 72;
const INDENT: usize = 2;

enum Node<'a> {
    Text(&'a str),
    List(Vec<Node<'a>>),
    Object(Vec<(&'a str, Node<'a>)>),
}

/// The text laid out, one condition a line; `None` when it is not JSON.
pub fn laid_out(text: &str) -> Option<String> {
    let node = parse(text)?;
    let mut out = String::new();
    write(&node, 0, 0, true, &mut out);
    Some(out)
}

/// The text without white space between its tokens; `None` when it is not JSON.
pub fn compact(text: &str) -> Option<String> {
    let node = parse(text)?;
    let mut out = String::new();
    inline(&node, "", ":", &mut out);
    Some(out)
}

/// Text other than white space before and after the one JSON object of the field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outside {
    pub before: Option<Range<usize>>,
    pub after: Option<Range<usize>>,
}

/// What lies outside the object the text holds; `None` when nothing does, or when there is no
/// object to be outside of.
pub fn outside(text: &str) -> Option<Outside> {
    let object = object(text)?;
    let before = trimmed(text, 0..object.start);
    let after = trimmed(text, object.end..text.len());
    (before.is_some() || after.is_some()).then_some(Outside { before, after })
}

/// Where the caret goes in a box that opens: the end of the last line inside the object that holds
/// more than closing brackets, so what is typed lands in it.
pub fn caret_inside(text: &str) -> Option<usize> {
    object(text).map(|object| caret_in(text, &object))
}

/// The same for an object of any notation with braces and brackets, at `object` of the text.
pub fn caret_in(text: &str, object: &Range<usize>) -> usize {
    let start = object.start + 1;
    let close = object.end - 1;
    let inner = &text[start..close];
    let mut end = inner.len();
    loop {
        let line_start = inner[..end].rfind('\n').map_or(0, |at| at + 1);
        let line = &inner[line_start..end];
        if !line.trim().chars().all(|c| matches!(c, ']' | '}')) {
            return start + line_start + line.trim_end().len();
        }
        if line_start == 0 {
            return close;
        }
        end = line_start - 1;
    }
}

/// The bytes of the first JSON object in the text, braces included.
pub fn object(text: &str) -> Option<Range<usize>> {
    let start = text.find('{')?;
    let mut values =
        serde_json::Deserializer::from_str(&text[start..]).into_iter::<serde_json::Value>();
    match values.next()? {
        Ok(serde_json::Value::Object(_)) => Some(start..start + values.byte_offset()),
        _ => None,
    }
}

fn trimmed(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let part = &text[range.clone()];
    let start = range.start + (part.len() - part.trim_start().len());
    let end = range.start + part.trim_end().len();
    (start < end).then_some(start..end)
}

fn parse(text: &str) -> Option<Node<'_>> {
    serde_json::from_str::<serde_json::Value>(text).ok()?;
    let mut reader = Reader { text, at: 0 };
    reader.value()
}

/// Reads text serde_json has already found to be JSON.
struct Reader<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Reader<'a> {
    fn skip_space(&mut self) {
        let rest = &self.text[self.at..];
        self.at += rest.len() - rest.trim_start().len();
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_space();
        self.text.as_bytes().get(self.at).copied()
    }

    fn value(&mut self) -> Option<Node<'a>> {
        match self.peek()? {
            b'{' => {
                self.at += 1;
                let mut members = Vec::new();
                while self.peek()? != b'}' {
                    let key = self.string()?;
                    self.peek()?;
                    self.at += 1;
                    members.push((key, self.value()?));
                    if self.peek()? == b',' {
                        self.at += 1;
                    }
                }
                self.at += 1;
                Some(Node::Object(members))
            }
            b'[' => {
                self.at += 1;
                let mut items = Vec::new();
                while self.peek()? != b']' {
                    items.push(self.value()?);
                    if self.peek()? == b',' {
                        self.at += 1;
                    }
                }
                self.at += 1;
                Some(Node::List(items))
            }
            b'"' => self.string().map(Node::Text),
            _ => {
                let start = self.at;
                let rest = &self.text[start..];
                let len = rest
                    .find(|c: char| matches!(c, ',' | ']' | '}') || c.is_whitespace())
                    .unwrap_or(rest.len());
                self.at += len;
                Some(Node::Text(&rest[..len]))
            }
        }
    }

    fn string(&mut self) -> Option<&'a str> {
        let start = self.at;
        let mut escaped = false;
        for (offset, c) in self.text[start + 1..].char_indices() {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => {
                    self.at = start + 1 + offset + 1;
                    return Some(&self.text[start..self.at]);
                }
                _ => {}
            }
        }
        None
    }
}

fn inline(node: &Node, comma: &str, colon: &str, out: &mut String) {
    match node {
        Node::Text(text) => out.push_str(text),
        Node::List(items) => {
            out.push('[');
            for (ix, item) in items.iter().enumerate() {
                if ix > 0 {
                    out.push(',');
                    out.push_str(comma);
                }
                inline(item, comma, colon, out);
            }
            out.push(']');
        }
        Node::Object(members) => {
            out.push('{');
            for (ix, (key, value)) in members.iter().enumerate() {
                if ix > 0 {
                    out.push(',');
                    out.push_str(comma);
                }
                out.push_str(key);
                out.push_str(colon);
                inline(value, comma, colon, out);
            }
            out.push('}');
        }
    }
}

fn one_line(node: &Node) -> String {
    let mut out = String::new();
    inline(node, " ", ": ", &mut out);
    out
}

/// A list of objects is a list of conditions: one a line, however short.
fn breaks(node: &Node, column: usize, top: bool) -> bool {
    match node {
        Node::Text(_) => false,
        Node::List(items) if items.is_empty() => false,
        Node::Object(members) if members.is_empty() => false,
        Node::List(items) if items.iter().all(|item| matches!(item, Node::Object(_))) => true,
        _ => top || column + one_line(node).chars().count() + 1 > WIDTH,
    }
}

/// `node` written from `column` of a line indented by `indent`.
fn write(node: &Node, indent: usize, column: usize, top: bool, out: &mut String) {
    if !breaks(node, column, top) {
        out.push_str(&one_line(node));
        return;
    }
    match node {
        Node::Object(members) if !top && members.len() == 1 => {
            let (key, value) = &members[0];
            let head = format!("{{{key}: ");
            let at = column + head.chars().count();
            if breaks(value, at, false) {
                out.push_str(&head);
                write(value, indent, at, false, out);
                out.push('}');
                return;
            }
            open(node, indent, out);
        }
        Node::Object(_) | Node::List(_) => open(node, indent, out),
        Node::Text(text) => out.push_str(text),
    }
}

/// The members or the items, each on a line of its own.
fn open(node: &Node, indent: usize, out: &mut String) {
    let inner = indent + INDENT;
    let pad = " ".repeat(inner);
    let (start, end, count) = match node {
        Node::Object(members) => ('{', '}', members.len()),
        Node::List(items) => ('[', ']', items.len()),
        Node::Text(_) => return,
    };
    out.push(start);
    for ix in 0..count {
        out.push('\n');
        out.push_str(&pad);
        match node {
            Node::Object(members) => {
                let (key, value) = &members[ix];
                out.push_str(key);
                out.push_str(": ");
                write(value, inner, inner + key.chars().count() + 2, false, out);
            }
            Node::List(items) => write(&items[ix], inner, inner, false, out),
            Node::Text(_) => {}
        }
        if ix + 1 < count {
            out.push(',');
        }
    }
    out.push('\n');
    out.push_str(&" ".repeat(indent));
    out.push(end);
}

#[cfg(test)]
mod tests {
    use super::{Outside, caret_inside, compact, laid_out, outside};

    #[test]
    fn each_condition_is_a_line_and_a_group_of_one_key_holds_its_list() {
        let text = r#"{"must":[{"key":"country","match":{"value":"VN"}},{"should":[{"key":"price","range":{"gte":500}},{"key":"tags","match":{"value":"sale"}}]}]}"#;
        assert_eq!(
            laid_out(text).unwrap(),
            r#"{
  "must": [
    {"key": "country", "match": {"value": "VN"}},
    {"should": [
      {"key": "price", "range": {"gte": 500}},
      {"key": "tags", "match": {"value": "sale"}}
    ]}
  ]
}"#
        );
    }

    #[test]
    fn a_condition_too_long_for_a_line_puts_each_key_on_one() {
        let text = r#"{"must":[{"key":"created","range":{"gte":"2026-01-01T00:00:00Z","lt":"2026-02-01T00:00:00Z"}}]}"#;
        assert_eq!(
            laid_out(text).unwrap(),
            r#"{
  "must": [
    {
      "key": "created",
      "range": {
        "gte": "2026-01-01T00:00:00Z",
        "lt": "2026-02-01T00:00:00Z"
      }
    }
  ]
}"#
        );
    }

    #[test]
    fn only_white_space_changes() {
        let text = "{ \"z\" : 1.50 , \"a\":[ 1e3, -0, true, null ],\n\"s\":\"a, {b}: [c] \\\" \\\\\",\"é\":\"\u{1F600}\" }";
        assert_eq!(
            laid_out(text).unwrap(),
            "{\n  \"z\": 1.50,\n  \"a\": [1e3, -0, true, null],\n  \"s\": \"a, {b}: [c] \\\" \\\\\",\n  \"é\": \"\u{1F600}\"\n}"
        );
        assert_eq!(
            compact(text).unwrap(),
            "{\"z\":1.50,\"a\":[1e3,-0,true,null],\"s\":\"a, {b}: [c] \\\" \\\\\",\"é\":\"\u{1F600}\"}"
        );
    }

    #[test]
    fn laid_out_and_compact_go_back_to_the_same_text() {
        let text = r#"{"must":[{"key":"country","match":{"value":"VN"}},{"has_id":[1,2,3]}],"must_not":[]}"#;
        assert_eq!(compact(&laid_out(text).unwrap()).unwrap(), text);
        assert_eq!(laid_out(&laid_out(text).unwrap()), laid_out(text));
    }

    #[test]
    fn empty_and_not_an_object() {
        assert_eq!(laid_out("{}").unwrap(), "{}");
        assert_eq!(laid_out(" [ ] ").unwrap(), "[]");
        assert_eq!(laid_out("[1,2]").unwrap(), "[\n  1,\n  2\n]");
        assert_eq!(laid_out("7").unwrap(), "7");
        assert_eq!(laid_out(r#"{"must":[]}"#).unwrap(), "{\n  \"must\": []\n}");
    }

    #[test]
    fn text_that_is_not_json_is_left_alone() {
        for text in [
            "",
            "{",
            r#"{"must": [{"key": "country" "match": 1}]}"#,
            "{\"a\":1} x",
            "{'a': 1}",
        ] {
            assert_eq!(laid_out(text), None, "{text}");
            assert_eq!(compact(text), None, "{text}");
        }
    }

    #[test]
    fn what_is_typed_after_or_before_the_object_is_outside_it() {
        let text = "{\n  \"must\": []\n}\nabc  \n";
        let found = outside(text).unwrap();
        assert_eq!(found.before, None);
        assert_eq!(&text[found.after.unwrap()], "abc");
        let text = "x {\"a\": 1} ";
        assert_eq!(
            outside(text),
            Some(Outside {
                before: Some(0..1),
                after: None
            })
        );
        let text = "[{\"a\": \"}\"}] ,";
        let found = outside(text).unwrap();
        assert_eq!(&text[found.before.unwrap()], "[");
        assert_eq!(&text[found.after.unwrap()], "] ,");
        assert_eq!(&"{}{}"[outside("{}{}").unwrap().after.unwrap()], "{}");
    }

    #[test]
    fn nothing_is_outside_white_space_unfinished_json_or_no_object() {
        for text in [
            "",
            "  {\"a\": 1}\n\n",
            "{}",
            "{\"a\": ",
            "{\"must\": [{\"key\": \"a\"\n  ]\n}\n x",
            "{\"a\": } x",
            "[1, 2] x",
            "\"a{b\" {\"a\": 1}",
            "abc",
        ] {
            assert_eq!(outside(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_caret_goes_after_the_last_condition_inside_the_object() {
        let text = laid_out(r#"{"must":[{"key":"country","match":{"value":"VN"}}]}"#).unwrap();
        let at = caret_inside(&text).unwrap();
        assert_eq!(
            &text[..at],
            "{\n  \"must\": [\n    {\"key\": \"country\", \"match\": {\"value\": \"VN\"}}"
        );
        let text = laid_out(r#"{"has_id":[1,2]}"#).unwrap();
        assert_eq!(
            &text[..caret_inside(&text).unwrap()],
            "{\n  \"has_id\": [1, 2]"
        );
        let text = laid_out(
            r#"{"must":[{"should":[{"key":"price","range":{"gte":500}},{"key":"tags","match":{"value":"sale"}}]}]}"#,
        )
        .unwrap();
        let at = caret_inside(&text).unwrap();
        assert!(
            text[..at].ends_with("{\"key\": \"tags\", \"match\": {\"value\": \"sale\"}}"),
            "{text}"
        );
        assert_eq!(&text[at..], "\n    ]}\n  ]\n}");
    }

    #[test]
    fn the_caret_goes_before_the_brace_of_an_empty_object() {
        assert_eq!(caret_inside("{}"), Some(1));
        assert_eq!(caret_inside("  {}  "), Some(3));
        assert_eq!(caret_inside("{\n}"), Some(2));
        assert_eq!(caret_inside(r#"{"a": 1}"#), Some(7));
        assert_eq!(caret_inside("{\"a\": "), None);
        assert_eq!(caret_inside("[1]"), None);
        assert_eq!(caret_inside(""), None);
    }
}
