//! Where a statement breaks into lines.
//!
//! Brackets and `CASE … END` are groups. The layout walks the statement once and asks at each
//! group whether it fits in the rest of the line: if so it stays on the line, if not it breaks
//! by the rule of its kind, and the groups inside it are asked in turn. Only tokens and the
//! place of comments decide, never the old line breaks, so a formatted text formats to itself.

use qd_core::DbKind;

use super::{
    Atom, AtomKind, OPERATOR, SPACEABLE, Style, atoms, separable, token_text, upper_cased,
};
use crate::token::{Token, TokenKind};

const NONE: usize = usize::MAX;
/// Groups nested deeper than this stay on their line.
const MAX_DEPTH: usize = 40;

/// The words the layout looks at, by length: most names differ from all of them there.
#[rustfmt::skip]
const WORDS: &[&str] = &[
    "AS", "BY", "DO", "IF", "IN", "IS", "NO", "ON", "OR",
    "ALL", "AND", "DIV", "END", "FOR", "KEY", "NOT", "ROW", "SET", "TOP", "USE", "XML", "XOR",
    "CASE", "DROP", "ELSE", "EXEC", "FROM", "FULL", "GLOB", "HASH", "INTO", "JOIN", "JSON",
    "LEFT", "LIKE", "LOOP", "NEXT", "PROC", "ROLE", "ROWS", "RULE", "THEN", "TIES", "TYPE",
    "USER", "VIEW", "WHEN", "WITH",
    "ALTER", "APPLY", "BEGIN", "CROSS", "EVENT", "FETCH", "FIRST", "GRANT", "GROUP", "ILIKE",
    "INDEX", "INNER", "LIMIT", "MERGE", "ORDER", "OUTER", "PRINT", "QUICK", "RANGE", "RIGHT",
    "RLIKE", "SHARE", "TABLE", "THROW", "UNION", "USING", "VALUE", "WHERE", "WHILE",
    "BROWSE", "COMMIT", "CREATE", "DELETE", "ESCAPE", "EXCEPT", "EXISTS", "GROUPS", "HAVING",
    "IGNORE", "INSERT", "OFFSET", "OPTION", "OUTPUT", "POLICY", "REGEXP", "RETURN", "SCHEMA",
    "SELECT", "UPDATE", "VALUES", "WINDOW",
    "BETWEEN", "DECLARE", "DEFAULT", "EXECUTE", "EXPLAIN", "NATURAL", "NOTHING", "PERCENT",
    "REPLACE", "TRIGGER",
    "CONFLICT", "DATABASE", "DISTINCT", "FUNCTION", "INTERVAL", "ROLLBACK", "SEQUENCE",
    "TRUNCATE",
    "DUPLICATE", "EXTENSION", "INTERSECT", "PARTITION", "PROCEDURE", "RAISERROR", "RECURSIVE",
    "RETURNING",
    "DISTINCTROW",
    "LOW_PRIORITY", "SQL_NO_CACHE",
    "HIGH_PRIORITY", "STRAIGHT_JOIN",
    "SQL_BIG_RESULT",
    "SQL_SMALL_RESULT",
    "SQL_BUFFER_RESULT",
    "SQL_CALC_FOUND_ROWS",
];

const LONGEST_WORD: usize = "SQL_CALC_FOUND_ROWS".len();

/// A value follows these: a `-` after them is a sign, and no clause starts after them.
const EXPECT_VALUE: &[&str] = &[
    "ALL",
    "AND",
    "AS",
    "BETWEEN",
    "BY",
    "CASE",
    "DISTINCT",
    "DIV",
    "ELSE",
    "ESCAPE",
    "EXCEPT",
    "EXISTS",
    "FROM",
    "GLOB",
    "HAVING",
    "ILIKE",
    "IN",
    "INTERSECT",
    "INTERVAL",
    "INTO",
    "IS",
    "JOIN",
    "LIKE",
    "LIMIT",
    "NOT",
    "OFFSET",
    "ON",
    "OR",
    "REGEXP",
    "RETURN",
    "RETURNING",
    "RLIKE",
    "SELECT",
    "SET",
    "TABLE",
    "THEN",
    "TOP",
    "UNION",
    "USING",
    "VALUES",
    "WHEN",
    "WHERE",
    "XOR",
];

/// What starts another statement in T-SQL, where nothing has to end the one before.
const TSQL_STATEMENTS: &[&str] = &[
    "ALTER",
    "BEGIN",
    "COMMIT",
    "CREATE",
    "DECLARE",
    "DELETE",
    "DROP",
    "END",
    "EXEC",
    "EXECUTE",
    "GRANT",
    "IF",
    "INSERT",
    "MERGE",
    "PRINT",
    "RAISERROR",
    "RETURN",
    "ROLLBACK",
    "SET",
    "THROW",
    "TRUNCATE",
    "UPDATE",
    "USE",
    "WHILE",
];

fn known_word(word: &str) -> &'static str {
    let mut upper = [0; LONGEST_WORD];
    let Some(upper) = upper.get_mut(..word.len()) else {
        return "";
    };
    upper.copy_from_slice(word.as_bytes());
    upper.make_ascii_uppercase();
    WORDS
        .binary_search_by(|known| {
            let by_length = known.len().cmp(&upper.len());
            by_length.then_with(|| known.bytes().cmp(upper.iter().copied()))
        })
        .map_or("", |index| WORDS[index])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Comment {
    /// Not a comment.
    No,
    /// Something follows it on its line.
    Inline,
    /// At the end of a line of code.
    Trailing,
    /// Alone on its line.
    Own,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClauseKind {
    Plain,
    /// Items between commas, after a header that ends before this atom.
    List(usize),
    /// The rows of `VALUES`.
    Rows,
    /// The queries of `WITH`; the header ends before this atom.
    Ctes(usize),
    /// `WHERE` and `HAVING`.
    Conditions,
    Join,
    CreateTable,
}

struct Clause {
    start: usize,
    kind: ClauseKind,
}

/// What the layout knows of an atom.
struct Mark {
    /// The word in upper case, if the layout looks at it.
    word: &'static str,
    /// A symbol of one character.
    symbol: u8,
    comment: Comment,
    /// The end of the group the atom opens, or `NONE`.
    close: usize,
    /// A space before the atom when it stays on the line.
    spaced: bool,
    /// A line break may go before the atom.
    breakable: bool,
    /// A line break has to stay before the atom.
    forced: bool,
    /// Forced breaks before the atom, its own left out.
    forced_count: usize,
    /// Columns of all the atoms before this one, on one line.
    columns: usize,
}

struct Layout<'a> {
    text: &'a str,
    tokens: &'a [Token],
    atoms: Vec<Atom>,
    kind: DbKind,
    style: &'a Style,
    /// One for each atom, and one more for the end.
    marks: Vec<Mark>,
    out: String,
    column: usize,
    depth: usize,
}

pub(super) fn layout(text: &str, tokens: &[Token], kind: DbKind, style: &Style) -> String {
    let mut layout = Layout::new(text, tokens, kind, style);
    let end = layout.atoms.len();
    if layout.is_laid_out()
        && let Some(clauses) = layout.clauses(0, end)
    {
        layout.query(&clauses, end, None, 0);
    } else {
        layout.as_written();
    }
    layout.out
}

impl<'a> Layout<'a> {
    fn new(text: &'a str, tokens: &'a [Token], kind: DbKind, style: &'a Style) -> Self {
        let atoms = atoms(text, tokens, kind);
        let mark = |word, symbol| Mark {
            word,
            symbol,
            comment: Comment::No,
            close: NONE,
            spaced: false,
            breakable: false,
            forced: false,
            forced_count: 0,
            columns: 0,
        };
        let mut marks = Vec::with_capacity(atoms.len() + 1);
        for atom in &atoms {
            let token = &tokens[atom.first];
            marks.push(match token.kind {
                _ if atom.first != atom.last => mark("", 0),
                TokenKind::Word => mark(known_word(token_text(text, token)), 0),
                TokenKind::Other => mark("", text.as_bytes()[token.range.start]),
                _ => mark("", 0),
            });
        }
        marks.push(mark("", 0));
        let mut layout = Self {
            text,
            tokens,
            atoms,
            kind,
            style,
            marks,
            out: String::with_capacity(text.len() + text.len() / 4),
            column: 0,
            depth: 0,
        };
        layout.find_comments();
        layout.find_groups();
        layout.measure();
        layout
    }

    // ── What the atoms are ───────────────────────────────────────────────────────────────────

    fn is(&self, i: usize, symbol: u8) -> bool {
        self.marks[i].symbol == symbol
    }

    fn atom_text(&self, i: usize) -> &'a str {
        let atom = &self.atoms[i];
        &self.text[self.tokens[atom.first].range.start..self.tokens[atom.last].range.end]
    }

    fn is_comment(&self, i: usize) -> bool {
        self.marks[i].comment != Comment::No
    }

    /// The whitespace before the atom has a line break.
    fn was_broken(&self, i: usize) -> bool {
        self.atoms[i]
            .space
            .is_some_and(|space| self.text[self.tokens[space].range.clone()].contains(['\n', '\r']))
    }

    fn find_comments(&mut self) {
        let count = self.atoms.len();
        let is_comment = |i: usize| {
            matches!(
                self.atoms[i].kind,
                AtomKind::LineComment | AtomKind::BlockComment
            )
        };
        if !(0..count).any(is_comment) {
            return;
        }
        // Only comments from the atom to the end of its line.
        let mut only_comments = vec![false; count];
        for i in (0..count).rev().filter(|&i| is_comment(i)) {
            only_comments[i] = self.atoms[i].kind == AtomKind::LineComment
                || i + 1 == count
                || self.was_broken(i + 1)
                || only_comments[i + 1];
        }
        let mut comments = Vec::with_capacity(count);
        for (i, &only_comments) in only_comments.iter().enumerate() {
            let starts_line = i == 0 || self.was_broken(i) || comments[i - 1] == Comment::Own;
            let ends_line = self.atoms[i].kind == AtomKind::LineComment
                || i + 1 == count
                || self.was_broken(i + 1);
            comments.push(if !is_comment(i) {
                Comment::No
            } else if starts_line && only_comments {
                Comment::Own
            } else if ends_line {
                Comment::Trailing
            } else {
                Comment::Inline
            });
        }
        for (mark, comment) in self.marks.iter_mut().zip(comments) {
            mark.comment = comment;
        }
    }

    /// Pairs brackets, and `CASE` with `END`. What has no partner is no group, so half-written
    /// SQL still has a layout.
    fn find_groups(&mut self) {
        let mut open: Vec<usize> = Vec::new();
        let mut round = 0;
        for i in 0..self.atoms.len() {
            let mark = &self.marks[i];
            let is_keyword = self.atoms[i].kind == AtomKind::Keyword;
            match mark.symbol {
                b'(' => {
                    open.push(i);
                    round += 1;
                }
                b'[' => open.push(i),
                b')' if round > 0 => {
                    round -= 1;
                    while let Some(start) = open.pop() {
                        if self.is(start, b'(') {
                            self.marks[start].close = i;
                            break;
                        }
                    }
                }
                b']' => {
                    if let Some(start) = open.pop_if(|start| self.marks[*start].symbol == b'[') {
                        self.marks[start].close = i;
                    }
                }
                _ if is_keyword && mark.word == "CASE" => open.push(i),
                _ if is_keyword && mark.word == "END" => {
                    if let Some(start) = open.pop_if(|start| self.marks[*start].word == "CASE") {
                        self.marks[start].close = i;
                    }
                }
                _ => {}
            }
        }
    }

    fn measure(&mut self) {
        let (mut columns, mut forced_count) = (0, 0);
        for i in 0..self.atoms.len() {
            self.marks[i].columns = columns;
            self.marks[i].forced_count = forced_count;
            if i > 0 {
                self.marks[i].spaced = self.wants_space(i);
                self.marks[i].breakable = !self.ends_batch(i)
                    && (self.atoms[i].space.is_some()
                        || separable(self.text, self.tokens, self.atoms[i].first));
                self.marks[i].forced = self.is_forced(i);
            }
            columns += usize::from(self.marks[i].spaced);
            let text = self.atom_text(i);
            columns += match self.atoms[i].kind {
                AtomKind::LineComment => 0,
                AtomKind::Keyword | AtomKind::Symbol => text.len(),
                _ => width(text.split(['\n', '\r']).next().unwrap_or(text)),
            };
            forced_count += usize::from(self.marks[i].forced);
        }
        let end = self.atoms.len();
        self.marks[end].columns = columns;
        self.marks[end].forced_count = forced_count;
    }

    /// A column named `go` must not land on a line of its own, where it would end the batch.
    fn ends_batch(&self, i: usize) -> bool {
        self.kind == DbKind::SqlServer && self.atom_text(i).eq_ignore_ascii_case("go")
    }

    fn is_forced(&self, i: usize) -> bool {
        // PostgreSQL joins two strings only across a line break.
        let string = |i: usize| self.tokens[self.atoms[i].last].kind == TokenKind::String;
        matches!(self.marks[i - 1].comment, Comment::Own | Comment::Trailing)
            || self.marks[i].comment == Comment::Own
            || (string(i - 1) && string(i) && self.was_broken(i))
    }

    fn wants_space(&self, i: usize) -> bool {
        if self.is(i, b')') || self.is(i, b',') {
            return false;
        }
        if self.is_comment(i - 1) || self.is_comment(i) {
            return true;
        }
        if self.is(i - 1, b'(') {
            return false;
        }
        if self.atoms[i].space.is_some() {
            return true;
        }
        if !separable(self.text, self.tokens, self.atoms[i].first) {
            return false;
        }
        if self.is(i - 1, b',') || self.is(i - 1, b';') {
            return true;
        }
        if self.is_operator(i - 1) {
            let word = matches!(self.atoms[i].kind, AtomKind::Keyword | AtomKind::Name);
            return self.takes_spaces(i - 1)
                || (word && self.is(i - 1, b'*') && !self.is_binary(i - 1));
        }
        !self.is_operator(i) || self.takes_spaces(i) || self.expects_value(i - 1)
    }

    fn is_operator(&self, i: usize) -> bool {
        self.atoms[i].kind == AtomKind::Symbol && self.atom_text(i).starts_with(is_operator_char)
    }

    /// An operator between two values that gets a space on both sides.
    fn takes_spaces(&self, i: usize) -> bool {
        let operator = self.atom_text(i);
        let signed = operator.ends_with(['+', '-', '~', '!']);
        if !operator.chars().all(|c| SPACEABLE.contains(c))
            || operator.contains("--")
            || operator.starts_with("->")
            || (signed && operator.len() > 1)
        {
            return false;
        }
        // `a -1`: a sign or a minus, left as written.
        if signed && self.atoms[i].space.is_some() {
            return false;
        }
        self.is_binary(i)
            && (self.atoms[i].space.is_some()
                || separable(self.text, self.tokens, self.atoms[i].first))
            && (self.atoms[i + 1].space.is_some()
                || separable(self.text, self.tokens, self.atoms[i + 1].first))
    }

    /// A long expression may go on to the next line before one of these.
    fn is_wrappable(&self, i: usize) -> bool {
        self.atoms[i].kind == AtomKind::Symbol
            && self.marks[i].breakable
            && self.marks[i].spaced
            && matches!(self.atom_text(i), "||" | "+" | "-" | "*" | "/" | "%")
            && self.is_binary(i)
    }

    fn is_binary(&self, i: usize) -> bool {
        i > 0
            && i + 1 < self.atoms.len()
            && self.ends_value(i - 1)
            && !self.is(i + 1, b',')
            && !self.is(i + 1, b')')
    }

    fn expects_value(&self, i: usize) -> bool {
        self.atoms[i].kind == AtomKind::Keyword
            && EXPECT_VALUE.binary_search(&self.marks[i].word).is_ok()
    }

    fn ends_value(&self, i: usize) -> bool {
        match self.atoms[i].kind {
            AtomKind::Name | AtomKind::Value => true,
            AtomKind::Keyword => !self.expects_value(i),
            AtomKind::Symbol => self.is(i, b')') || self.is(i, b']'),
            AtomKind::Delimiter | AtomKind::LineComment | AtomKind::BlockComment => false,
        }
    }

    fn next_code(&self, from: usize, to: usize) -> Option<usize> {
        (from..to).find(|&i| !self.is_comment(i))
    }

    fn previous_code(&self, before: usize, from: usize) -> Option<usize> {
        (from..before).rev().find(|&i| !self.is_comment(i))
    }

    fn word_after(&self, i: usize, to: usize) -> &'static str {
        self.next_code(i + 1, to)
            .map_or("", |next| self.marks[next].word)
    }

    /// The atom after this one on the same level.
    fn step_over(&self, i: usize) -> usize {
        match self.marks[i].close {
            NONE => i + 1,
            close => close + 1,
        }
    }

    /// Comments right before `i` that start a line belong to it.
    fn with_comments(&self, i: usize, from: usize) -> usize {
        let mut start = i;
        for at in (from..i).rev() {
            match self.marks[at].comment {
                Comment::Own => start = at,
                Comment::Inline if self.was_broken(at) => start = at,
                Comment::Inline => {}
                Comment::Trailing | Comment::No => break,
            }
        }
        start
    }

    /// Comments that end the line `from` starts on, after a comma, a bracket or a header.
    fn after_trailing(&self, from: usize, to: usize) -> usize {
        let mut i = from;
        while i < to && self.marks[i].comment == Comment::Inline && !self.was_broken(i) {
            i += 1;
        }
        if i < to && self.marks[i].comment == Comment::Trailing {
            i + 1
        } else {
            from
        }
    }

    // ── Writing ──────────────────────────────────────────────────────────────────────────────

    fn step(&self) -> usize {
        self.style.indent_width
    }

    fn new_line(&mut self, indent: usize) {
        self.out.push_str(self.style.newline);
        self.out.extend(std::iter::repeat_n(' ', indent));
        self.column = indent;
    }

    /// Writes one atom, on a new line at `line` if there is one. A break that has to be there
    /// goes below `base`, the indent of the line it continues.
    fn put(&mut self, i: usize, line: Option<usize>, base: usize) {
        let line = match line {
            _ if i == 0 => None,
            Some(indent) if self.marks[i].breakable => Some(indent),
            _ if self.marks[i].forced => {
                let aligned = self.is_comment(i)
                    || self.marks[i - 1].comment == Comment::Own
                    || self.is(i, b',');
                Some(if aligned { base } else { base + self.step() })
            }
            _ => None,
        };
        if let Some(indent) = line {
            self.new_line(indent);
        } else if i > 0 && self.marks[i].spaced {
            self.out.push(' ');
            self.column += 1;
        }
        self.put_text(i);
    }

    fn put_text(&mut self, i: usize) {
        let text = self.atom_text(i);
        if self.style.uppercase
            && self.atoms[i].kind == AtomKind::Keyword
            && upper_cased(text, self.kind)
        {
            let start = self.out.len();
            self.out.push_str(text);
            self.out[start..].make_ascii_uppercase();
        } else {
            self.out.push_str(text);
        }
        let last_line = match self.atoms[i].kind {
            AtomKind::Keyword | AtomKind::Symbol => None,
            _ => text.rfind(['\n', '\r']),
        };
        match last_line {
            Some(end) => self.column = width(&text[end + 1..]),
            None => self.column += width(text),
        }
    }

    fn flat(&mut self, from: usize, to: usize, line: Option<usize>, base: usize) {
        for i in from..to {
            self.put(i, line.filter(|_| i == from), base);
        }
    }

    /// The atoms fit on the line after what is written, with no break that has to be there.
    fn fits(&self, from: usize, to: usize) -> bool {
        self.marks[to].forced_count == self.marks[from].forced_count
            && self.column + self.marks[to].columns - self.marks[from].columns
                <= self.style.line_width
    }

    /// Writes atoms of one level, each group in it by [`Self::group`].
    fn run(&mut self, from: usize, to: usize, mut line: Option<usize>, base: usize) {
        let mut i = from;
        while i < to {
            let own = self.marks[i].comment == Comment::Own;
            if line.is_none() && i > from && self.is_wrappable(i) && self.wraps(i, to, base) {
                line = Some(base + self.step());
            }
            self.put(i, line, base);
            let close = self.marks[i].close;
            if close < to {
                self.group(i, close, to, base);
                i = close;
            }
            i += 1;
            if !own {
                line = None;
            }
        }
    }

    /// What goes up to the next operator does not fit here, and does on a line of its own.
    fn wraps(&self, i: usize, to: usize, base: usize) -> bool {
        let mut end = self.step_over(i);
        while end < to && !self.is_wrappable(end) && !self.marks[end].forced {
            end = self.step_over(end);
        }
        let end = end.min(to);
        !self.fits(i, end)
            && base + self.step() + self.marks[end].columns - self.marks[i].columns
                <= self.style.line_width
    }

    /// The rest of a group whose first atom is written.
    fn group(&mut self, open: usize, close: usize, to: usize, base: usize) {
        let mut rest = close + 1;
        while rest < to && !self.marks[rest].forced && !self.is_wrappable(rest) {
            rest += 1;
            if self.marks[rest - 1].close != NONE {
                break;
            }
        }
        let after = self.marks[rest].columns - self.marks[close + 1].columns;
        // What follows is too long for the last line of the group as well: breaking the group
        // would not help it.
        let helps = base + 1 + after <= self.style.line_width;
        let end = if helps { rest } else { close + 1 };
        if self.fits(open + 1, close + 1)
            && self.column + self.marks[end].columns - self.marks[open + 1].columns
                <= self.style.line_width
            || self.depth >= MAX_DEPTH
            || self.is(open, b'[')
        {
            self.flat(open + 1, close + 1, None, base);
            return;
        }
        self.depth += 1;
        if self.is(open, b'(') {
            self.bracket(open, close, base);
        } else {
            self.case(open, close, base);
        }
        self.depth -= 1;
    }

    fn case(&mut self, open: usize, close: usize, base: usize) {
        let inner = base + self.step();
        let body = self.after_trailing(open + 1, close);
        self.flat(open + 1, body, None, base);
        let is_branch = |layout: &Self, i: usize| matches!(layout.marks[i].word, "WHEN" | "ELSE");
        let parts = self.split_before(body, close, is_branch);
        let branch_first = self
            .next_code(body, close)
            .is_some_and(|first| is_branch(self, first));
        if parts.len() == 1 && !branch_first {
            self.flat(body, close + 1, None, base);
            return;
        }
        self.each_part(&parts, close, branch_first.then_some(inner), inner);
        self.put(close, Some(base), base);
    }

    fn bracket(&mut self, open: usize, close: usize, base: usize) {
        let inner = base + self.step();
        let body = self.after_trailing(open + 1, close);
        self.flat(open + 1, body, None, base);
        let Some(first) = self.next_code(body, close) else {
            self.run(body, close, Some(inner), inner);
            self.put(close, None, base);
            return;
        };
        if self.starts_query(first, close)
            && let Some(clauses) = self.clauses(body, close)
        {
            self.query(&clauses, close, Some(inner), inner);
            self.put(close, Some(base), base);
            return;
        }
        if self.is_window(first, close) {
            let parts = self.split_before(body, close, |layout, i| {
                i > first && layout.is_window_part(i, close)
            });
            self.each_part(&parts, close, Some(inner), inner);
            self.put(close, Some(base), base);
            return;
        }
        let items = self.items(body, close);
        if items.len() > 1 {
            if self.are_simple(&items, close) {
                self.fill(&items, close, inner);
            } else {
                self.each_item(&items, close, inner);
            }
            self.put(close, Some(base), base);
            return;
        }
        let joins = self.split_before(body, close, |layout, i| {
            layout.join_at(i, body, close).is_some()
        });
        if joins.len() > 1 {
            self.run(joins[0], joins[1], Some(inner), inner);
            for (n, &start) in joins.iter().enumerate().skip(1) {
                let end = joins.get(n + 1).copied().unwrap_or(close);
                self.join(start, end, Some(inner), inner);
            }
            self.put(close, Some(base), base);
            return;
        }
        let conditions = self.conditions(body, close);
        let short =
            inner + self.marks[close].columns - self.marks[body].columns <= self.style.line_width;
        if conditions.len() > 1
            || short
            || self.marks[close].forced_count > self.marks[body].forced_count
            || (body..close).any(|i| self.marks[i].close != NONE || self.is_wrappable(i))
        {
            self.each_part(&conditions, close, Some(inner), inner);
            self.put(close, Some(base), base);
        } else {
            self.flat(body, close + 1, None, base);
        }
    }

    // ── Parts of a level ─────────────────────────────────────────────────────────────────────

    /// The start of each part of a level: `from`, and every atom `starts` picks, with the
    /// comments above it.
    fn split_before(
        &self,
        from: usize,
        to: usize,
        starts: impl Fn(&Self, usize) -> bool,
    ) -> Vec<usize> {
        let mut parts = vec![from];
        let mut i = from;
        while i < to {
            if i > from && self.marks[i].breakable && starts(self, i) {
                self.start_part(&mut parts, i);
            }
            i = self.step_over(i);
        }
        parts
    }

    /// A part starts at `i`, unless there is only a comment before it.
    fn start_part(&self, parts: &mut Vec<usize>, i: usize) {
        let last = parts[parts.len() - 1];
        let start = self.with_comments(i, last);
        if self.next_code(last, start).is_some() {
            parts.push(start);
        }
    }

    /// Parts that start with `AND` or `OR`; the `AND` of `BETWEEN` starts none.
    fn conditions(&self, from: usize, to: usize) -> Vec<usize> {
        let mut parts = vec![from];
        let mut between = false;
        let mut i = from;
        while i < to {
            match self.marks[i].word {
                "BETWEEN" => between = true,
                "AND" if between => between = false,
                "AND" | "OR" if i > from && self.marks[i].breakable => {
                    self.start_part(&mut parts, i);
                }
                _ => {}
            }
            i = self.step_over(i);
        }
        parts
    }

    /// The start of each item between commas. A comment that ends the line of the comma stays
    /// with the item before.
    fn items(&self, from: usize, to: usize) -> Vec<usize> {
        let mut items = vec![from];
        let mut i = from;
        while i < to {
            if self.is(i, b',') {
                let start = self.after_trailing(i + 1, to);
                if self.next_code(start, to).is_some() {
                    items.push(start);
                }
            }
            i = self.step_over(i);
        }
        items
    }

    fn each_part(&mut self, parts: &[usize], to: usize, first: Option<usize>, indent: usize) {
        for (n, &start) in parts.iter().enumerate() {
            let end = parts.get(n + 1).copied().unwrap_or(to);
            let line = if n == 0 { first } else { Some(indent) };
            self.run(start, end, line, indent);
        }
    }

    fn each_item(&mut self, items: &[usize], to: usize, indent: usize) {
        for (n, &start) in items.iter().enumerate() {
            let end = items.get(n + 1).copied().unwrap_or(to);
            self.run(start, end, self.item_line(items, n, indent), indent);
        }
    }

    /// A comment before a comma keeps the comma on the next line, and the item stays with it.
    fn item_line(&self, items: &[usize], n: usize, indent: usize) -> Option<usize> {
        let comma = items[n].wrapping_sub(1);
        let after_comma =
            n > 0 && comma > items[n - 1] && self.is(comma, b',') && self.marks[comma].forced;
        (!after_comma).then_some(indent)
    }

    /// Only names and plain values: such a list fills its lines.
    fn are_simple(&self, items: &[usize], to: usize) -> bool {
        if self.marks[to].forced_count > self.marks[items[0]].forced_count {
            return false;
        }
        items.iter().enumerate().all(|(n, &start)| {
            let mut end = items.get(n + 1).copied().unwrap_or(to);
            if end > start && self.is(end - 1, b',') {
                end -= 1;
            }
            let plain = |i: usize| {
                matches!(
                    self.atoms[i].kind,
                    AtomKind::Name | AtomKind::Value | AtomKind::Keyword
                )
            };
            match end - start {
                0 => true,
                1 => plain(start),
                2 => (self.is(start, b'-') || self.is(start, b'+')) && plain(start + 1),
                _ => false,
            }
        })
    }

    fn fill(&mut self, items: &[usize], to: usize, indent: usize) {
        for (n, &start) in items.iter().enumerate() {
            let end = items.get(n + 1).copied().unwrap_or(to);
            let line = (n == 0 || !self.fits(start, end)).then_some(indent);
            self.flat(start, end, line, indent);
        }
    }

    fn is_window(&self, first: usize, to: usize) -> bool {
        self.is_window_part(first, to)
            || self
                .next_code(first + 1, to)
                .is_some_and(|next| self.is_window_part(next, to))
    }

    fn is_window_part(&self, i: usize, to: usize) -> bool {
        match self.marks[i].word {
            "PARTITION" | "ORDER" => self.word_after(i, to) == "BY",
            "ROWS" | "RANGE" | "GROUPS" => self.word_after(i, to) == "BETWEEN",
            _ => false,
        }
    }

    /// The `JOIN` or `APPLY` of a join whose first word is at `i`.
    fn join_at(&self, i: usize, from: usize, to: usize) -> Option<usize> {
        let word = self.marks[i].word;
        if !matches!(
            word,
            "JOIN"
                | "LEFT"
                | "RIGHT"
                | "INNER"
                | "FULL"
                | "CROSS"
                | "OUTER"
                | "NATURAL"
                | "STRAIGHT_JOIN"
        ) || !self.is_settled(i, from)
        {
            return None;
        }
        let mut at = i;
        loop {
            match self.marks[at].word {
                "JOIN" | "APPLY" | "STRAIGHT_JOIN" => return Some(at),
                "LEFT" | "RIGHT" | "INNER" | "FULL" | "CROSS" | "OUTER" | "NATURAL" | "HASH"
                | "LOOP" | "MERGE" => at = self.next_code(at + 1, to)?,
                _ => return None,
            }
        }
    }

    // ── Clauses ──────────────────────────────────────────────────────────────────────────────

    /// Statements with a layout of their own; the others keep the line breaks they have.
    fn is_laid_out(&self) -> bool {
        let end = self.atoms.len();
        let Some(first) = self.next_code(0, end) else {
            return false;
        };
        let known = match self.marks[first].word {
            "SELECT" | "WITH" | "INSERT" | "UPDATE" | "DELETE" | "REPLACE" | "VALUES" | "TABLE"
            | "EXPLAIN" => true,
            "CREATE" => self.created(first).is_some(),
            _ => self.is(first, b'('),
        };
        known
            && !(0..end).any(|i| {
                self.atoms[i].kind == AtomKind::Delimiter && self.next_code(i + 1, end).is_some()
            })
    }

    /// The `TABLE` or `VIEW` of a `CREATE`.
    fn created(&self, create: usize) -> Option<usize> {
        const OTHERS: &[&str] = &[
            "DATABASE",
            "EVENT",
            "EXTENSION",
            "FUNCTION",
            "INDEX",
            "POLICY",
            "PROC",
            "PROCEDURE",
            "ROLE",
            "RULE",
            "SCHEMA",
            "SEQUENCE",
            "TRIGGER",
            "TYPE",
            "USER",
        ];
        (create + 1..self.atoms.len())
            .find(|&i| {
                matches!(self.marks[i].word, "TABLE" | "VIEW" | "AS")
                    || OTHERS.contains(&self.marks[i].word)
                    || self.is(i, b'(')
            })
            .filter(|&i| matches!(self.marks[i].word, "TABLE" | "VIEW"))
    }

    /// A query, or queries in brackets of their own with `UNION` between them.
    fn starts_query(&self, first: usize, to: usize) -> bool {
        let (mut first, mut to) = (first, to);
        for _ in 0..MAX_DEPTH {
            match self.marks[first].word {
                "SELECT" | "WITH" | "UPDATE" | "VALUES" => return true,
                "INSERT" => return self.word_after(first, to) == "INTO",
                "DELETE" => return self.word_after(first, to) == "FROM",
                _ => {}
            }
            let close = self.marks[first].close;
            if close >= to
                || !matches!(self.word_after(close, to), "UNION" | "INTERSECT" | "EXCEPT")
            {
                return false;
            }
            match self.next_code(first + 1, close) {
                Some(inside) => (first, to) = (inside, close),
                None => return false,
            }
        }
        false
    }

    /// A clause may start at `i`: what is before it is complete.
    fn is_settled(&self, i: usize, from: usize) -> bool {
        self.previous_code(i, from)
            .is_some_and(|before| self.ends_value(before) || self.is(before, b'*'))
    }

    fn is_cte(&self, with: usize, to: usize) -> bool {
        let mut name = self.next_code(with + 1, to);
        if name.is_some_and(|i| self.marks[i].word == "RECURSIVE") {
            name = name.and_then(|i| self.next_code(i + 1, to));
        }
        let Some(name) = name else { return false };
        let mut after = self.next_code(name + 1, to);
        if let Some(columns) = after
            && self.marks[columns].close < to
        {
            after = self.next_code(self.marks[columns].close + 1, to);
        }
        matches!(self.atoms[name].kind, AtomKind::Name | AtomKind::Keyword)
            && after.is_some_and(|i| self.marks[i].word == "AS")
    }

    /// Words between `SELECT` and its first item.
    fn select_header(&self, select: usize, to: usize) -> usize {
        let mut end = select + 1;
        while end < to {
            let next = |i: usize| self.next_code(i + 1, to);
            end = match self.marks[end].word {
                "ALL"
                | "DISTINCTROW"
                | "HIGH_PRIORITY"
                | "STRAIGHT_JOIN"
                | "SQL_BIG_RESULT"
                | "SQL_BUFFER_RESULT"
                | "SQL_CALC_FOUND_ROWS"
                | "SQL_NO_CACHE"
                | "SQL_SMALL_RESULT" => end + 1,
                "DISTINCT" => match next(end) {
                    Some(on)
                        if self.marks[on].word == "ON"
                            && next(on).is_some_and(|open| self.marks[open].close < to) =>
                    {
                        next(on).map_or(on + 1, |open| self.marks[open].close + 1)
                    }
                    _ => end + 1,
                },
                "TOP" if self.kind == DbKind::SqlServer => {
                    let mut last = match next(end) {
                        Some(count) if self.marks[count].close < to => self.marks[count].close,
                        Some(count) => count,
                        None => return end + 1,
                    };
                    if let Some(percent) = next(last)
                        && self.marks[percent].word == "PERCENT"
                    {
                        last = percent;
                    }
                    if let Some(with) = next(last)
                        && self.marks[with].word == "WITH"
                        && let Some(ties) = next(with)
                        && self.marks[ties].word == "TIES"
                    {
                        last = ties;
                    }
                    last + 1
                }
                _ if self.marks[end].comment == Comment::Inline => end + 1,
                _ => return end,
            };
        }
        end
    }

    /// The end of the header of `ON CONFLICT … DO UPDATE SET` or `ON DUPLICATE KEY UPDATE`, and
    /// whether assignments follow it.
    fn upsert_header(&self, on: usize, to: usize) -> (usize, bool) {
        let next = |i: usize| self.next_code(i + 1, to);
        let word = |i: Option<usize>| i.map_or("", |i| self.marks[i].word);
        let Some(second) = next(on) else {
            return (to, false);
        };
        if self.marks[second].word == "DUPLICATE" {
            let key = next(second);
            let update = key.and_then(next);
            return match update {
                Some(update) if word(key) == "KEY" && self.marks[update].word == "UPDATE" => {
                    (update + 1, true)
                }
                _ => (second + 1, false),
            };
        }
        let mut i = second + 1;
        while i < to {
            if self.marks[i].word == "DO" {
                let update = next(i);
                let set = update.and_then(next);
                return match (word(update), set) {
                    ("UPDATE", Some(set)) if self.marks[set].word == "SET" => (set + 1, true),
                    _ => (update.map_or(to, |last| last + 1), false),
                };
            }
            i = self.step_over(i);
        }
        (to, false)
    }

    /// `DELETE FROM`, with what may stand between the two words.
    fn delete_header(&self, delete: usize, to: usize) -> usize {
        let mut i = delete + 1;
        while i < to {
            let between = matches!(
                self.marks[i].word,
                "LOW_PRIORITY" | "QUICK" | "IGNORE" | "TOP" | "PERCENT"
            ) || self.is_comment(i)
                || self.is(i, b'(')
                || self.atoms[i].kind == AtomKind::Value;
            if self.marks[i].word == "FROM" {
                return i + 1;
            }
            if !between {
                break;
            }
            i = self.step_over(i);
        }
        delete + 1
    }

    /// The clauses of a query, or `None` for several T-SQL statements with nothing between them.
    fn clauses(&self, from: usize, to: usize) -> Option<Vec<Clause>> {
        let mut clauses: Vec<Clause> = Vec::new();
        let mut verb = "";
        // `LIMIT` or `OFFSET`, while its clause is open.
        let mut tail = "";
        let mut creating = false;
        let mut i = from;
        while i < to {
            if self.is_comment(i) {
                i += 1;
                continue;
            }
            let word = self.marks[i].word;
            let first = clauses.is_empty();
            let next = self.next_code(i + 1, to);
            let after = next.map_or("", |next| self.marks[next].word);
            let settled = !first && self.is_settled(i, from);
            let query_start = first
                || self.previous_code(i, from).is_some_and(|i| {
                    matches!(
                        self.marks[i].word,
                        "UNION" | "INTERSECT" | "EXCEPT" | "ALL" | "DISTINCT" | "AS"
                    )
                });
            let several = self.kind == DbKind::SqlServer && from == 0 && settled;
            let mut found: Option<(ClauseKind, usize)> = None;
            if creating {
                creating =
                    !(word == "SELECT" || word == "AS" || (word == "WITH" && self.is_cte(i, to)));
            }
            if !(creating || word.is_empty() || !self.marks[i].breakable && i > from) {
                found = match word {
                    "WITH" if first || self.is_cte(i, to) => {
                        let recursive = usize::from(after == "RECURSIVE");
                        let header = next
                            .map_or(i + 1, |next| if recursive == 1 { next + 1 } else { i + 1 });
                        Some((ClauseKind::Ctes(header), header))
                    }
                    "SELECT" => {
                        if several && !matches!(verb, "" | "INSERT") {
                            return None;
                        }
                        verb = word;
                        let header = self.select_header(i, to);
                        Some((ClauseKind::List(header), header))
                    }
                    "VALUES" if (query_start || settled) && self.starts_rows(next) => {
                        Some((ClauseKind::Rows, i + 1))
                    }
                    "VALUE"
                        if settled
                            && matches!(verb, "INSERT" | "REPLACE")
                            && next.is_some_and(|next| self.is(next, b'(')) =>
                    {
                        Some((ClauseKind::Rows, i + 1))
                    }
                    "INSERT" | "UPDATE" | "REPLACE" | "DELETE"
                        if first || (settled && verb.is_empty()) =>
                    {
                        verb = word;
                        let end = if word == "DELETE" {
                            self.delete_header(i, to)
                        } else {
                            i + 1
                        };
                        Some((ClauseKind::Plain, end))
                    }
                    "CREATE" if first => {
                        creating = true;
                        let table = self
                            .created(i)
                            .is_some_and(|created| self.marks[created].word == "TABLE");
                        let kind = if table {
                            ClauseKind::CreateTable
                        } else {
                            ClauseKind::Plain
                        };
                        Some((kind, i + 1))
                    }
                    "EXPLAIN" if first => Some((ClauseKind::Plain, i + 1)),
                    "TABLE" if query_start => Some((ClauseKind::Plain, i + 1)),
                    "FROM" if !self.after_distinct(i, from) => {
                        Some((ClauseKind::List(i + 1), i + 1))
                    }
                    "WHERE" | "HAVING" => Some((ClauseKind::Conditions, i + 1)),
                    "GROUP" | "ORDER" if after == "BY" => {
                        let header = next.map_or(i + 1, |by| by + 1);
                        Some((ClauseKind::List(header), header))
                    }
                    "LIMIT" => Some((ClauseKind::Plain, i + 1)),
                    "OFFSET" if settled && tail != "LIMIT" && self.starts_value(next) => {
                        Some((ClauseKind::Plain, i + 1))
                    }
                    "FETCH" if settled && tail != "OFFSET" && matches!(after, "FIRST" | "NEXT") => {
                        Some((ClauseKind::Plain, i + 1))
                    }
                    "UNION" | "INTERSECT" | "EXCEPT" => {
                        verb = "";
                        Some((ClauseKind::Plain, i + 1))
                    }
                    "SET" if settled && matches!(verb, "UPDATE" | "INSERT" | "REPLACE") => {
                        // Only one `SET` belongs to the statement.
                        verb = "SET";
                        Some((ClauseKind::List(i + 1), i + 1))
                    }
                    "RETURNING" if settled || tail == "DEFAULT" => {
                        Some((ClauseKind::List(i + 1), i + 1))
                    }
                    "WINDOW" if settled && self.is_cte(i, to) => {
                        Some((ClauseKind::List(i + 1), i + 1))
                    }
                    "USING"
                        if verb == "DELETE" && !next.is_some_and(|next| self.is(next, b'(')) =>
                    {
                        Some((ClauseKind::List(i + 1), i + 1))
                    }
                    "ON" if matches!(after, "CONFLICT" | "DUPLICATE") && settled => {
                        let (end, assigns) = self.upsert_header(i, to);
                        let kind = if assigns {
                            ClauseKind::List(end)
                        } else {
                            ClauseKind::Plain
                        };
                        Some((kind, end))
                    }
                    "DEFAULT" if after == "VALUES" && settled => {
                        Some((ClauseKind::Plain, next.map_or(i + 1, |next| next + 1)))
                    }
                    "INTO" if verb == "SELECT" && settled => Some((ClauseKind::Plain, i + 1)),
                    "FOR"
                        if settled
                            && matches!(
                                after,
                                "UPDATE" | "SHARE" | "NO" | "KEY" | "JSON" | "XML" | "BROWSE"
                            ) =>
                    {
                        Some((ClauseKind::Plain, next.map_or(i + 1, |next| next + 1)))
                    }
                    "OUTPUT"
                        if self.kind == DbKind::SqlServer
                            && settled
                            && matches!(verb, "INSERT" | "UPDATE" | "DELETE" | "SET") =>
                    {
                        Some((ClauseKind::List(i + 1), i + 1))
                    }
                    "OPTION"
                        if self.kind == DbKind::SqlServer
                            && settled
                            && next.is_some_and(|next| self.is(next, b'(')) =>
                    {
                        Some((ClauseKind::Plain, i + 1))
                    }
                    _ => self
                        .join_at(i, from, to)
                        .map(|join| (ClauseKind::Join, join + 1)),
                };
            }
            if let Some((kind, end)) = found {
                let start = if first {
                    from
                } else {
                    self.with_comments(i, from)
                };
                clauses.push(Clause { start, kind });
                tail = word;
                i = end.max(i + 1);
                continue;
            }
            if several && self.was_broken(i) && TSQL_STATEMENTS.contains(&word) {
                return None;
            }
            let after_set_operator = self.marks[i].close != NONE
                && matches!(tail, "UNION" | "INTERSECT" | "EXCEPT")
                && query_start;
            if first || after_set_operator {
                let start = if first {
                    from
                } else {
                    self.with_comments(i, from)
                };
                clauses.push(Clause {
                    start,
                    kind: ClauseKind::Plain,
                });
                tail = "";
            }
            i = self.step_over(i);
        }
        let comments = self.with_comments(to, clauses.last().map_or(to, |last| last.start + 1));
        if comments < to {
            clauses.push(Clause {
                start: comments,
                kind: ClauseKind::Plain,
            });
        }
        Some(clauses)
    }

    fn starts_rows(&self, next: Option<usize>) -> bool {
        next.is_none_or(|next| self.is(next, b'(') || self.marks[next].word == "ROW")
    }

    fn starts_value(&self, next: Option<usize>) -> bool {
        next.is_none_or(|next| {
            matches!(
                self.atoms[next].kind,
                AtomKind::Name | AtomKind::Value | AtomKind::Keyword
            ) || self.is(next, b'(')
        })
    }

    /// The `FROM` of `IS DISTINCT FROM`.
    fn after_distinct(&self, i: usize, from: usize) -> bool {
        self.previous_code(i, from).is_some_and(|distinct| {
            self.marks[distinct].word == "DISTINCT"
                && self
                    .previous_code(distinct, from)
                    .is_some_and(|is| matches!(self.marks[is].word, "IS" | "NOT"))
        })
    }

    fn query(&mut self, clauses: &[Clause], to: usize, first: Option<usize>, indent: usize) {
        for (n, clause) in clauses.iter().enumerate() {
            let end = clauses.get(n + 1).map_or(to, |next| next.start);
            let line = if n == 0 { first } else { Some(indent) };
            self.clause(clause, end, line, indent);
        }
    }

    fn clause(&mut self, clause: &Clause, to: usize, line: Option<usize>, indent: usize) {
        let inner = indent + self.step();
        let start = clause.start;
        let word = self.next_code(start, to).unwrap_or(start);
        match clause.kind {
            ClauseKind::Plain => self.run(start, to, line, indent),
            ClauseKind::Join => self.join(start, to, line, indent),
            ClauseKind::CreateTable => self.create_table(start, to, line, indent),
            ClauseKind::Conditions => {
                let body = self.after_trailing(word + 1, to);
                self.run(start, body, line, indent);
                if body == to {
                    return;
                }
                let parts = self.conditions(body, to);
                let below = self.marks[body].forced.then_some(inner);
                let base = if parts.len() > 1 || self.marks[body].forced {
                    inner
                } else {
                    indent
                };
                self.each_part(&parts, to, below, base);
            }
            ClauseKind::List(header) => {
                let body = self.after_trailing(header.min(to), to);
                self.run(start, body, line, indent);
                if body == to {
                    return;
                }
                if self.fits(body, to) {
                    self.flat(body, to, None, indent);
                    return;
                }
                let items = self.items(body, to);
                if items.len() == 1 && !self.marks[body].forced {
                    self.run(body, to, None, indent);
                } else {
                    self.each_item(&items, to, inner);
                }
            }
            ClauseKind::Rows | ClauseKind::Ctes(_) => {
                let header = match clause.kind {
                    ClauseKind::Ctes(header) => header,
                    _ => word + 1,
                };
                let body = self.after_trailing(header.min(to), to);
                self.run(start, body, line, indent);
                if body == to {
                    return;
                }
                let items = self.items(body, to);
                if items.len() == 1 && !self.marks[body].forced {
                    self.run(body, to, None, indent);
                } else if clause.kind == ClauseKind::Rows {
                    for (n, &start) in items.iter().enumerate() {
                        let end = items.get(n + 1).copied().unwrap_or(to);
                        self.row(start, end, self.item_line(&items, n, inner), inner);
                    }
                } else {
                    self.each_item(&items, to, inner);
                }
            }
        }
    }

    /// One of several rows of `VALUES`: one line, however long.
    fn row(&mut self, from: usize, to: usize, mut line: Option<usize>, base: usize) {
        for i in from..to {
            self.put(i, line, base);
            if self.marks[i].comment != Comment::Own {
                line = None;
            }
        }
    }

    fn join(&mut self, start: usize, to: usize, line: Option<usize>, indent: usize) {
        let inner = indent + self.step();
        let mut on = start;
        while on < to && !(self.marks[on].word == "ON" && self.marks[on].breakable) {
            on = self.step_over(on);
        }
        let on = self.with_comments(on.min(to), start);
        self.run(start, on, line, indent);
        if on == to {
            return;
        }
        if self.fits(on, to) {
            self.flat(on, to, None, indent);
        } else {
            let parts = self.conditions(on, to);
            self.each_part(&parts, to, Some(inner), inner);
        }
    }

    fn create_table(&mut self, start: usize, to: usize, line: Option<usize>, indent: usize) {
        let mut open = start;
        while open < to && self.marks[open].close == NONE {
            open += 1;
        }
        let columns = if open < to && self.is(open, b'(') {
            self.items(open + 1, self.marks[open].close).len()
        } else {
            0
        };
        if columns < 2 {
            self.run(start, to, line, indent);
            return;
        }
        let close = self.marks[open].close;
        let inner = indent + self.step();
        self.run(start, open, line, indent);
        self.put(open, None, indent);
        let body = self.after_trailing(open + 1, close);
        self.flat(open + 1, body, None, indent);
        let items = self.items(body, close);
        self.each_item(&items, close, inner);
        self.put(close, Some(indent), indent);
        self.run(close + 1, to, None, indent);
    }

    // ── Statements without a layout ──────────────────────────────────────────────────────────

    /// Keeps the line breaks and what indents the lines; only spaces and case change.
    fn as_written(&mut self) {
        for i in 0..self.atoms.len() {
            let space = self.atoms[i].space.map_or("", |space| {
                let text = token_text(self.text, &self.tokens[space]);
                text.find(['\n', '\r']).map_or("", |line| &text[line..])
            });
            if !space.is_empty() && i > 0 {
                self.out.push_str(space);
            } else if i > 0 && self.marks[i].spaced {
                self.out.push(' ');
            }
            self.put_text(i);
        }
    }
}

fn is_operator_char(c: char) -> bool {
    OPERATOR.contains(c)
}

fn width(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.chars().count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_lists_are_sorted() {
        assert!(WORDS.is_sorted_by_key(|word| (word.len(), *word)));
        assert!(EXPECT_VALUE.is_sorted());
        for word in EXPECT_VALUE.iter().chain(TSQL_STATEMENTS) {
            assert_eq!(known_word(&word.to_lowercase()), *word);
        }
        assert_eq!(known_word("orders"), "");
        assert!(WORDS.iter().all(|word| word.len() <= LONGEST_WORD));
    }
}
