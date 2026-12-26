//! A document as the rows of a tree: a key or an item on each, those inside the branches the user
//! opened under them. Each branch comes in parts, since one array may hold a million items.
//! Nothing here touches the UI, so the panel runs it off the UI thread.

use std::collections::HashMap;
use std::ops::Range;

use qd_core::{DocumentChange, DocumentNode, DocumentNodes, DocumentStep, NodeClass};
use rust_i18n::t;

use crate::result::count;

/// How many keys or items of one branch come at a time.
pub const PART: usize = 500;
/// A row shows at most this much of a long value.
const SHOWN_CHARS: usize = 400;
/// A menu shows a value this long beside the item that copies it.
const SHORT_CHARS: usize = 24;

/// The branches opened, by the names on the way to each, and how many of its keys or items it
/// shows. By name, so that they are open in the next document too.
pub type Opened = HashMap<Vec<String>, usize>;

/// What an edit made of a value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mark {
    #[default]
    Same,
    /// It is another value, or a closed branch has one inside.
    Changed,
    Added,
    /// The document has the key no more. Its row stays, with what was read.
    Removed,
}

/// A document with edits as it was before them.
pub struct Before<'a> {
    pub nodes: &'a dyn Fn(&[usize], Range<usize>) -> DocumentNodes,
    /// Whether the value at the one place was the one that is now at the other.
    pub same: &'a dyn Fn(&[usize], &[usize]) -> bool,
    pub changes: &'a [DocumentChange],
}

#[derive(Clone, Debug, PartialEq)]
pub struct TreeRow {
    /// Its place in each branch on the way, as `ResultBuffer::nodes` takes it. That of a key
    /// removed is in the document as it was read.
    pub at: Vec<usize>,
    /// The keys on the way to it, and its own; an item goes by its number.
    pub path: Vec<String>,
    /// Which of `path` are items.
    pub items: Vec<bool>,
    pub mark: Mark,
    pub line: Line,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Value {
        kind: &'static str,
        class: NodeClass,
        /// On one line.
        text: String,
        /// How many keys or items a branch has.
        inside: Option<usize>,
        open: bool,
    },
    /// The end of a branch, `at` and `path` its own, that has `rest` more.
    More { rest: usize },
}

impl TreeRow {
    /// How many branches it is inside.
    pub fn depth(&self) -> usize {
        match self.line {
            Line::Value { .. } => self.path.len().saturating_sub(1),
            Line::More { .. } => self.path.len(),
        }
    }

    /// The key, or the number of an item.
    pub fn name(&self) -> &str {
        self.path.last().map_or("", String::as_str)
    }

    /// The way to it, as an edit names it.
    pub fn steps(&self) -> Vec<DocumentStep> {
        let named = self.path.iter().zip(&self.items);
        named
            .map(|(name, item)| match item {
                true => DocumentStep::Item(name.parse().unwrap_or_default()),
                false => DocumentStep::Key(name.clone()),
            })
            .collect()
    }

    pub fn is_at(&self, at: &[DocumentStep]) -> bool {
        at.len() == self.path.len() && leads(&self.path, &self.items, at)
    }

    /// It is what the branch at `at` holds, on any level, or the end of a part of it.
    pub fn is_inside(&self, at: &[DocumentStep]) -> bool {
        let longer = match self.line {
            Line::Value { .. } => self.path.len() > at.len(),
            Line::More { .. } => self.path.len() >= at.len(),
        };
        longer && leads(&self.path[..at.len()], &self.items[..at.len()], at)
    }

    pub fn is_item(&self) -> bool {
        self.items.last().copied().unwrap_or_default()
    }

    pub fn class(&self) -> Option<NodeClass> {
        match &self.line {
            Line::Value { class, .. } => Some(*class),
            Line::More { .. } => None,
        }
    }

    /// `said` stands for its value, which nobody typed.
    pub fn leave_out(&mut self, said: String) {
        if let Line::Value {
            class,
            text,
            inside,
            ..
        } = &mut self.line
        {
            (*class, *text, *inside) = (NodeClass::Null, said, None);
        }
    }

    /// The path of the column that shows it, which goes through an array to the keys of its items;
    /// for an item, that of its array. `None` inside an array of arrays, where no column goes.
    pub fn column(&self) -> Option<Vec<String>> {
        let last = self.items.iter().rposition(|item| !item)?;
        let way = &self.items[..=last];
        let reached = !way.windows(2).any(|two| two == [true, true]);
        let keys = self.path.iter().zip(way);
        reached.then(|| {
            keys.filter(|(_, item)| !**item)
                .map(|(key, _)| key.clone())
                .collect()
        })
    }

    /// The type, and how many items an array has: the keys of an object are few and in view.
    pub fn kind(&self) -> String {
        match &self.line {
            Line::Value {
                kind,
                class: NodeClass::Array,
                inside: Some(items),
                ..
            } => format!("{kind} · {}", count(*items)),
            Line::Value { kind, .. } => (*kind).to_owned(),
            Line::More { .. } => String::new(),
        }
    }

    pub fn is_open(&self) -> bool {
        matches!(self.line, Line::Value { open: true, .. })
    }

    /// The key, the value and the type; an open branch without its value. What an edit made of it
    /// comes last: the color alone says it in the row.
    pub fn label(&self) -> String {
        match &self.line {
            Line::Value { text, open, .. } => {
                let text = if *open { "" } else { text };
                let parts = [self.name(), text, &self.kind()];
                let parts: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
                let label = parts.join(" ");
                match self.mark {
                    Mark::Same => label,
                    Mark::Changed => t!("value.row_changed", row = label).into(),
                    Mark::Added => t!("value.row_added", row = label).into(),
                    Mark::Removed => t!("value.row_removed", row = label).into(),
                }
            }
            Line::More { rest } => {
                let next = count((*rest).min(PART));
                t!("value.show_more", next = next, rest = count(*rest)).into()
            }
        }
    }

    /// A value that shows whole in a menu.
    pub fn is_short(&self) -> bool {
        match &self.line {
            Line::Value { text, inside, .. } => {
                inside.is_none() && text.chars().count() <= SHORT_CHARS && !text.ends_with('…')
            }
            Line::More { .. } => false,
        }
    }

    /// It has something to open.
    pub fn is_branch(&self) -> bool {
        self.mark != Mark::Removed
            && matches!(self.line, Line::Value { inside: Some(n), .. } if n > 0)
    }
}

/// The rows, and how many keys the document has. `nodes` gives some of what a branch holds, and
/// `before` is there for a document with edits.
pub fn rows(
    nodes: impl Fn(&[usize], Range<usize>) -> DocumentNodes,
    opened: &Opened,
    before: Option<Before<'_>>,
) -> (Vec<TreeRow>, usize) {
    let mut grown = Grown {
        nodes,
        opened,
        before,
        way: Way::default(),
        rows: Vec::new(),
    };
    let was = match grown.before {
        Some(_) => Was::At {
            at: Vec::new(),
            whole: false,
        },
        None => Was::Same,
    };
    let keys = grown.branch(&was);
    (grown.rows, keys)
}

/// Where a branch is.
#[derive(Default)]
struct Way {
    at: Vec<usize>,
    path: Vec<String>,
    items: Vec<bool>,
}

impl Way {
    fn push(&mut self, ix: usize, key: Option<String>) {
        self.at.push(ix);
        self.items.push(key.is_none());
        self.path.push(key.unwrap_or_else(|| ix.to_string()));
    }

    fn pop(&mut self) {
        self.at.pop();
        self.items.pop();
        self.path.pop();
    }

    fn row(&self, mark: Mark, line: Line) -> TreeRow {
        TreeRow {
            at: self.at.clone(),
            path: self.path.clone(),
            items: self.items.clone(),
            mark,
            line,
        }
    }

    fn is(&self, at: &[DocumentStep]) -> bool {
        at.len() == self.path.len() && self.leads_to(at)
    }

    /// Whether `at` goes to this place or through it.
    fn leads_to(&self, at: &[DocumentStep]) -> bool {
        leads(&self.path, &self.items, at)
    }
}

/// Whether `at` starts with the way of these names, some of which are the numbers of items.
fn leads(path: &[String], items: &[bool], at: &[DocumentStep]) -> bool {
    let named = path.iter().zip(items);
    let step = |((name, item), step): ((&String, &bool), &DocumentStep)| match step {
        DocumentStep::Key(key) => !item && key == name,
        DocumentStep::Item(place) => *item && place.to_string() == *name,
    };
    at.len() >= path.len() && named.zip(at).all(step)
}

/// What a branch was before the edits.
enum Was {
    /// No edit is in it, or around it.
    Same,
    /// It was not there.
    New,
    /// At this place. `whole`: it is another value as a whole, so that any part of it may be too.
    At { at: Vec<usize>, whole: bool },
}

struct Grown<'a, F> {
    nodes: F,
    opened: &'a Opened,
    before: Option<Before<'a>>,
    way: Way,
    rows: Vec<TreeRow>,
}

impl<F: Fn(&[usize], Range<usize>) -> DocumentNodes> Grown<'_, F> {
    /// The rows of what the branch holds; how much that is.
    fn branch(&mut self, was: &Was) -> usize {
        let opened = self.opened;
        let shown = opened.get(&self.way.path).copied().unwrap_or(PART);
        let found = (self.nodes)(&self.way.at, 0..shown);
        let came = found.nodes.len();
        let whole = came == found.total;
        let read = self.read(was, came);
        let places = places(&read, &found.nodes);
        let mut removed = self.removed(was, read, &places, whole);
        self.lay_removed(was, removed.remove(&None));
        for (ix, node) in found.nodes.into_iter().enumerate() {
            self.value(ix, node, was, places[ix]);
            self.lay_removed(was, removed.remove(&Some(ix)));
        }
        if !whole {
            let rest = found.total - came;
            self.rows
                .push(self.way.row(Mark::Same, Line::More { rest }));
        }
        found.total
    }

    /// What the branch held before, as far as `came` of what it holds now and the keys removed.
    fn read(&self, was: &Was, came: usize) -> Vec<DocumentNode> {
        match (was, &self.before) {
            (Was::At { at, .. }, Some(before)) => {
                (before.nodes)(at, 0..came + before.changes.len()).nodes
            }
            _ => Vec::new(),
        }
    }

    /// The keys that were in the branch and are not any more, each with its place then, by the
    /// value they come after. `places`: where each value there is now was; `whole`: these are all.
    fn removed(
        &mut self,
        was: &Was,
        read: Vec<DocumentNode>,
        places: &[Option<usize>],
        whole: bool,
    ) -> HashMap<Option<usize>, Vec<(usize, DocumentNode)>> {
        let mut now = vec![None; read.len()];
        for (ix, place) in places.iter().enumerate() {
            if let Some(place) = place {
                now[*place] = Some(ix);
            }
        }
        let mut removed: HashMap<_, Vec<_>> = HashMap::new();
        let mut after = None;
        for (ix, node) in read.into_iter().enumerate() {
            if now[ix].is_some() {
                after = now[ix];
                continue;
            }
            if node.key.is_some() && self.is_removed(was, ix, &node, whole) {
                removed.entry(after).or_default().push((ix, node));
            }
        }
        removed
    }

    fn is_removed(&mut self, was: &Was, ix: usize, node: &DocumentNode, whole: bool) -> bool {
        self.way.push(ix, node.key.clone());
        let changes = self.before.iter().flat_map(|before| before.changes);
        let mut here = changes.filter(|change| self.way.is(&change.at));
        let taken_out = here.any(|change| change.to.is_none());
        self.way.pop();
        taken_out || (whole && matches!(was, Was::At { whole: true, .. }))
    }

    fn lay_removed(&mut self, was: &Was, removed: Option<Vec<(usize, DocumentNode)>>) {
        let Was::At { at, .. } = was else {
            return;
        };
        for (ix, node) in removed.into_iter().flatten() {
            self.way.push(ix, node.key.clone());
            let mut row = self.way.row(Mark::Removed, line(node, false));
            row.at = at.iter().copied().chain([ix]).collect();
            self.rows.push(row);
            self.way.pop();
        }
    }

    /// The row of a value, and of what it holds when it is open. `place`: where it was.
    fn value(&mut self, ix: usize, node: DocumentNode, was: &Was, place: Option<usize>) {
        self.way.push(ix, node.key.clone());
        let open = node.inside.is_some_and(|n| n > 0) && self.opened.contains_key(&self.way.path);
        let (mark, was) = self.compare(was, place, open);
        self.rows.push(self.way.row(mark, line(node, open)));
        if open {
            self.branch(&was);
        }
        self.way.pop();
    }

    /// What the edits made of the value the way leads to, and what it was.
    fn compare(&self, was: &Was, place: Option<usize>, open: bool) -> (Mark, Was) {
        let (at, whole, before) = match (was, &self.before) {
            (Was::At { at, whole }, Some(before)) => (at, *whole, before),
            (Was::New, _) => return (Mark::Added, Was::New),
            _ => return (Mark::Same, Was::Same),
        };
        let edits = || {
            let changes = before.changes.iter();
            changes.filter(|change| self.way.leads_to(&change.at))
        };
        let edited = edits().any(|change| self.way.is(&change.at));
        let inside = edits().next().is_some();
        let Some(place) = place else {
            // An object comes with the first key put in it.
            return match whole || inside {
                true => (Mark::Added, Was::New),
                false => (Mark::Same, Was::Same),
            };
        };
        let at: Vec<usize> = at.iter().copied().chain([place]).collect();
        if !inside && !(whole && !(before.same)(&at, &self.way.at)) {
            return (Mark::Same, Was::Same);
        }
        let mark = match open && !edited {
            true => Mark::Same,
            false => Mark::Changed,
        };
        let whole = whole || edited;
        (mark, Was::At { at, whole })
    }
}

/// Where each of `now` was in `read`: a key by its name, an item by its number.
fn places(read: &[DocumentNode], now: &[DocumentNode]) -> Vec<Option<usize>> {
    let names = read.iter().enumerate();
    let names: HashMap<&str, usize> = names
        .filter_map(|(ix, node)| Some((node.key.as_deref()?, ix)))
        .collect();
    let place = |(ix, node): (usize, &DocumentNode)| match &node.key {
        Some(key) => names.get(key.as_str()).copied(),
        None => read.get(ix).filter(|was| was.key.is_none()).map(|_| ix),
    };
    now.iter().enumerate().map(place).collect()
}

fn line(node: DocumentNode, open: bool) -> Line {
    Line::Value {
        kind: node.kind,
        class: node.class,
        text: one_line(&node.text),
        inside: node.inside,
        open,
    }
}

/// The first line of a text, as a cell of the grid shows it.
fn one_line(text: &str) -> String {
    let line = text.split(['\n', '\r']).next().unwrap_or("");
    let cut = match line.char_indices().nth(SHOWN_CHARS) {
        Some((at, _)) => &line[..at],
        None => line,
    };
    match cut.len() < text.len() {
        true => format!("{cut}…"),
        false => cut.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use qd_core::{
        DocumentBytes, DocumentChange, DocumentNode, DocumentNodes, DocumentStep, DocumentValue,
        NodeClass,
    };

    use super::{
        Before, Line, Mark, Opened, PART, SHORT_CHARS, SHOWN_CHARS, TreeRow, one_line, rows,
    };

    fn node(key: Option<&str>, text: &str, inside: Option<usize>) -> DocumentNode {
        DocumentNode {
            key: key.map(str::to_owned),
            kind: "string",
            class: NodeClass::Text,
            text: text.to_owned(),
            inside,
        }
    }

    /// `{_id, items: [{sku}, 3], none: []}`, with `items` as long as asked.
    fn shop(items: usize) -> impl Fn(&[usize], std::ops::Range<usize>) -> DocumentNodes {
        move |at, range| {
            let all = match at {
                [] => vec![
                    node(Some("_id"), "7", None),
                    node(Some("items"), "[…]", Some(items)),
                    node(Some("none"), "[]", Some(0)),
                ],
                [1] => (0..items).map(|_| node(None, "{…}", Some(1))).collect(),
                [1, _] => vec![node(Some("sku"), "S1", None)],
                _ => Vec::new(),
            };
            DocumentNodes {
                total: all.len(),
                nodes: all
                    .into_iter()
                    .skip(range.start)
                    .take(range.len())
                    .collect(),
            }
        }
    }

    fn opened(paths: &[&[&str]]) -> Opened {
        let path = |path: &&[&str]| path.iter().map(|name| (*name).to_owned()).collect();
        paths.iter().map(|names| (path(names), PART)).collect()
    }

    fn outline(rows: &[TreeRow]) -> Vec<String> {
        rows.iter()
            .map(|row| {
                let indent = "  ".repeat(row.depth());
                match &row.line {
                    Line::More { rest } => format!("{indent}{rest} more"),
                    Line::Value { open, .. } => {
                        let mark = match (row.is_branch(), open) {
                            (false, _) => "",
                            (true, true) => "- ",
                            (true, false) => "+ ",
                        };
                        format!("{indent}{mark}{}", row.name())
                    }
                }
            })
            .collect()
    }

    #[test]
    fn only_the_branches_opened_show_what_they_hold() {
        let (closed, keys) = rows(shop(2), &Opened::new(), None);
        assert_eq!(keys, 3);
        assert_eq!(outline(&closed), ["_id", "+ items", "none"]);
        let (all, keys) = rows(
            shop(2),
            &opened(&[&["items"], &["items", "1"], &["none"]]),
            None,
        );
        assert_eq!(keys, 3);
        assert_eq!(
            outline(&all),
            ["_id", "- items", "  + 0", "  - 1", "    sku", "none"]
        );
        assert_eq!(all[4].at, [1, 1, 0]);
        assert_eq!(all[4].path, ["items", "1", "sku"]);
        // Open inside a branch that is closed: it waits for that one.
        let (hidden, _) = rows(shop(2), &opened(&[&["items", "1"]]), None);
        assert_eq!(outline(&hidden), ["_id", "+ items", "none"]);
        // The same branch in a document that does not have it.
        let (none, _) = rows(shop(0), &opened(&[&["items"], &["gone", "deep"]]), None);
        assert_eq!(outline(&none), ["_id", "items", "none"]);
    }

    #[test]
    fn a_long_branch_comes_in_parts() {
        let mut open = opened(&[&["items"]]);
        let (part, _) = rows(shop(1_200), &open, None);
        assert_eq!(part.len(), 3 + PART + 1);
        let more = &part[2 + PART];
        assert_eq!(more.line, Line::More { rest: 700 });
        assert_eq!(
            (more.depth(), &more.path[..]),
            (1, &["items".to_owned()][..])
        );
        *open.get_mut(&more.path).unwrap() += PART;
        let (next, _) = rows(shop(1_200), &open, None);
        assert_eq!(next[2 + 2 * PART].line, Line::More { rest: 200 });
        *open.get_mut(&more.path).unwrap() += PART;
        let (whole, _) = rows(shop(1_200), &open, None);
        assert_eq!(whole.len(), 3 + 1_200);
        assert_eq!(outline(&whole).last().unwrap(), "none");
    }

    #[test]
    fn a_column_goes_through_an_array_to_the_keys_of_its_items() {
        let (all, _) = rows(shop(2), &opened(&[&["items"], &["items", "1"]]), None);
        let columns: Vec<_> = all.iter().map(TreeRow::column).collect();
        let key = |names: &[&str]| Some(names.iter().map(|name| (*name).to_owned()).collect());
        assert_eq!(
            columns,
            [
                key(&["_id"]),
                key(&["items"]),
                key(&["items"]),
                key(&["items"]),
                key(&["items", "sku"]),
                key(&["none"]),
            ]
        );
        // `{grid: [[{x: 1}]]}`: the first list is a value of `grid`, and nothing leads further.
        let row = |items: &[bool]| TreeRow {
            at: vec![0; items.len()],
            path: items.iter().map(|_| "0".to_owned()).collect(),
            items: items.to_vec(),
            mark: Mark::Same,
            line: Line::More { rest: 0 },
        };
        assert_eq!(row(&[false, true]).column(), key(&["0"]));
        assert_eq!(row(&[false, true, true, false]).column(), None);
        assert_eq!(row(&[false, false]).column(), key(&["0", "0"]), "keys");
    }

    #[derive(Clone, Debug, PartialEq)]
    enum Held {
        Text(&'static str),
        Object(Vec<(&'static str, Held)>),
        Array(Vec<Held>),
    }

    use Held::{Array, Object, Text};

    impl Held {
        fn inside(&self) -> Vec<(Option<&'static str>, &Held)> {
            match self {
                Text(_) => Vec::new(),
                Object(keys) => keys.iter().map(|(key, held)| (Some(*key), held)).collect(),
                Array(items) => items.iter().map(|held| (None, held)).collect(),
            }
        }

        fn at(&self, at: &[usize]) -> Option<&Held> {
            at.iter()
                .try_fold(self, |held, ix| Some(held.inside().get(*ix)?.1))
        }

        fn nodes(&self, at: &[usize], range: std::ops::Range<usize>) -> DocumentNodes {
            let all = self.at(at).map(Held::inside).unwrap_or_default();
            let of = |(key, held): &(Option<&str>, &Held)| match held {
                Text(text) => node(*key, text, None),
                _ => node(*key, "…", Some(held.inside().len())),
            };
            let end = range.end.min(all.len());
            DocumentNodes {
                total: all.len(),
                nodes: all[range.start.min(end)..end].iter().map(of).collect(),
            }
        }
    }

    fn change(at: &str, to: bool) -> DocumentChange {
        let step = |name: &str| match name.parse() {
            Ok(place) => DocumentStep::Item(place),
            Err(_) => DocumentStep::Key(name.to_owned()),
        };
        DocumentChange {
            at: at.split('.').map(step).collect(),
            to: to.then(|| DocumentValue(DocumentBytes(Vec::new()))),
        }
    }

    /// `~` changed, `+` added, `-` removed.
    fn marks(read: &Held, now: &Held, changes: &[DocumentChange], open: &Opened) -> Vec<String> {
        let nodes = |at: &[usize], range| read.nodes(at, range);
        let same = |was: &[usize], at: &[usize]| read.at(was) == now.at(at);
        let before = Before {
            nodes: &nodes,
            same: &same,
            changes,
        };
        let (rows, _) = rows(|at, range| now.nodes(at, range), open, Some(before));
        let marked = |row: &TreeRow| {
            let mark = match row.mark {
                Mark::Same => "",
                Mark::Changed => "~",
                Mark::Added => "+",
                Mark::Removed => "-",
            };
            format!("{}{mark}{}", "  ".repeat(row.depth()), row.name())
        };
        rows.iter().map(marked).collect()
    }

    fn order() -> Held {
        let item = |sku| Object(vec![("sku", Text(sku)), ("quantity", Text("2"))]);
        Object(vec![
            ("_id", Text("1")),
            ("coupon", Text("X")),
            (
                "address",
                Object(vec![("city", Text("Turin")), ("zip", Text("7"))]),
            ),
            ("items", Array(vec![item("S1"), item("S2")])),
        ])
    }

    #[test]
    fn a_row_says_what_the_edits_made_of_its_value() {
        let item = |sku, quantity| Object(vec![("sku", Text(sku)), ("quantity", Text(quantity))]);
        let now = Object(vec![
            ("_id", Text("1")),
            (
                "address",
                Object(vec![
                    ("city", Text("Milan")),
                    ("zip", Text("7")),
                    ("district", Text("Centro")),
                ]),
            ),
            ("items", Array(vec![item("S1", "6"), item("S2", "2")])),
        ]);
        let changes = [
            change("address.city", true),
            change("address.district", true),
            change("items.0.quantity", true),
            change("coupon", false),
        ];
        let open = opened(&[&["address"], &["items"], &["items", "0"]]);
        assert_eq!(
            marks(&order(), &now, &changes, &open),
            [
                "_id",
                "-coupon",
                "address",
                "  ~city",
                "  zip",
                "  +district",
                "items",
                "  0",
                "    sku",
                "    ~quantity",
                "  1",
            ]
        );
        // Closed, a branch says that something in it is another value.
        assert_eq!(
            marks(&order(), &now, &changes, &Opened::new()),
            ["_id", "-coupon", "~address", "~items"]
        );
        let (rows, _) = rows(|at, range| now.nodes(at, range), &open, None);
        assert!(rows.iter().all(|row| row.mark == Mark::Same));
    }

    #[test]
    fn an_object_typed_as_a_whole_is_compared_key_by_key() {
        let mut now = order();
        let Object(keys) = &mut now else {
            unreachable!()
        };
        let geo = Object(vec![("lat", Text("7"))]);
        keys[2].1 = Object(vec![("geo", geo), ("city", Text("Turin"))]);
        keys[3].1 = Array(vec![Text("S1")]);
        let changes = [change("address", true), change("items", true)];
        let open = opened(&[&["address"], &["address", "geo"], &["items"]]);
        assert_eq!(
            marks(&order(), &now, &changes, &open),
            [
                "_id", "coupon", "~address", "  +geo", "    +lat", "  city", "  -zip", "~items",
                "  ~0",
            ]
        );
    }

    /// An object that came with the first key put in it is new, and so is all it holds.
    #[test]
    fn a_key_put_in_an_object_that_was_not_there_brings_it() {
        let read = Object(vec![("_id", Text("1"))]);
        let now = Object(vec![
            ("_id", Text("1")),
            ("address", Object(vec![("city", Text("Hue"))])),
        ]);
        let marks = marks(
            &read,
            &now,
            &[change("address.city", true)],
            &opened(&[&["address"]]),
        );
        assert_eq!(marks, ["_id", "+address", "  +city"]);
    }

    /// The keys removed stand where they were, those before every key left too, and their place is
    /// the one they had.
    #[test]
    fn a_key_removed_keeps_its_row_and_its_place() {
        let read = order();
        let now = Object(vec![("items", Array(Vec::new()))]);
        let changes = [
            change("_id", false),
            change("coupon", false),
            change("address", false),
            change("items", true),
        ];
        let nodes = |at: &[usize], range| read.nodes(at, range);
        let same = |_: &[usize], _: &[usize]| false;
        let before = Before {
            nodes: &nodes,
            same: &same,
            changes: &changes,
        };
        let open = opened(&[&["address"]]);
        let (rows, keys) = rows(|at, range| now.nodes(at, range), &open, Some(before));
        assert_eq!(keys, 1, "those the document has");
        let seen: Vec<_> = rows
            .iter()
            .map(|row| (row.name(), row.mark, &row.at[..]))
            .collect();
        assert_eq!(
            seen,
            [
                ("_id", Mark::Removed, &[0][..]),
                ("coupon", Mark::Removed, &[1]),
                ("address", Mark::Removed, &[2]),
                ("items", Mark::Changed, &[0]),
            ]
        );
        assert!(!rows[2].is_branch(), "nothing to open");
    }

    /// Of a long array only a part is there: what comes after it is not taken for removed.
    #[test]
    fn a_part_of_a_branch_tells_the_edits_of_that_part() {
        let long = |first| {
            let items = (0..PART + 20).map(|ix| Text(if ix == 0 { first } else { "x" }));
            let keys = std::iter::once(("tags", Array(items.collect())));
            Object(keys.collect())
        };
        let changes = [change("tags.0", true)];
        let (read, now) = (long("a"), long("b"));
        let marks = marks(&read, &now, &changes, &opened(&[&["tags"]]));
        assert_eq!(marks.len(), 1 + PART + 1);
        assert_eq!(marks[..3], ["tags", "  ~0", "  1"]);
        assert!(!marks[2..].iter().any(|row| row.contains(['~', '+', '-'])));
    }

    #[test]
    fn a_row_knows_the_way_to_it() {
        let (all, _) = rows(shop(2), &opened(&[&["items"], &["items", "1"]]), None);
        let steps = change("items.1.sku", true).at;
        assert_eq!(all[4].steps(), steps);
        assert!(all[4].is_at(&steps) && !all[3].is_at(&steps));
        let inside: Vec<bool> = all.iter().map(|row| row.is_inside(&steps[..1])).collect();
        assert_eq!(inside, [false, false, true, true, true, false]);
        assert!(all.iter().all(|row| row.is_inside(&[])));
        // A key named like the number of an item is another place.
        let key = [steps[0].clone(), DocumentStep::Key("1".into())];
        assert!(!all[3].is_at(&key));
    }

    #[test]
    fn a_menu_shows_a_short_value() {
        let row = |text: &str, inside| TreeRow {
            at: vec![0],
            path: vec!["a".to_owned()],
            items: vec![false],
            mark: Mark::Same,
            line: Line::Value {
                kind: "string",
                class: NodeClass::Text,
                text: text.to_owned(),
                inside,
                open: false,
            },
        };
        assert!(row("SKU-7919", None).is_short());
        assert!(!row(&"x".repeat(SHORT_CHARS + 1), None).is_short());
        assert!(!row(&one_line("a\nb"), None).is_short(), "cut");
        assert!(!row("[]", Some(0)).is_short());
    }

    #[test]
    fn a_value_shows_on_one_line() {
        assert_eq!(one_line("Hue"), "Hue");
        assert_eq!(one_line(""), "");
        assert_eq!(one_line("a\nb"), "a…");
        assert_eq!(one_line("\n"), "…");
        let long = "é".repeat(SHOWN_CHARS + 1);
        assert_eq!(one_line(&long), format!("{}…", "é".repeat(SHOWN_CHARS)));
        assert_eq!(one_line(&long[2..]), long[2..]);
    }
}
