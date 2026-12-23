use std::ops::Range;

use qd_core::DbKind;

use crate::token::{Token, TokenKind, tokenize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    /// The text to send: comments before it included, its delimiter and the whitespace around
    /// it left out.
    pub range: Range<usize>,
}

impl Statement {
    pub fn text<'a>(&self, source: &'a str) -> &'a str {
        &source[self.range.clone()]
    }
}

/// Parts holding only comments are left out: servers reject them as empty queries.
pub fn split(text: &str, kind: DbKind) -> Vec<Statement> {
    split_tokens(text, &tokenize(text, kind), kind)
}

/// `split` on tokens the caller already has for the whole text.
pub(crate) fn split_tokens(text: &str, tokens: &[Token], kind: DbKind) -> Vec<Statement> {
    spans(text, tokens, kind)
        .into_iter()
        .map(|span| span.statement)
        .collect()
}

/// The first `GO` line with a count (`GO 5`): the engine refuses the script, since it never sends a
/// batch more than once.
pub fn repeated_batch(text: &str, kind: DbKind) -> Option<Range<usize>> {
    tokenize(text, kind)
        .into_iter()
        .find(|token| token.kind == TokenKind::BatchSeparator && token.range.len() > 2)
        .map(|token| token.range)
}

/// The statement the cursor is in, or right after (same line, or blank lines below it);
/// the first one when the cursor is above all of them.
pub fn statement_at(text: &str, cursor: usize, kind: DbKind) -> Option<Statement> {
    let mut spans = spans(text, &tokenize(text, kind), kind);
    let index = match spans.iter().position(|span| cursor <= span.end) {
        None => spans.len().checked_sub(1)?,
        Some(i) if cursor < spans[i].statement.range.start => i.saturating_sub(1),
        Some(i) => i,
    };
    Some(spans.swap_remove(index).statement)
}

struct Span {
    statement: Statement,
    /// After the delimiter, or the end of the statement when it has none.
    end: usize,
}

fn spans(text: &str, tokens: &[Token], kind: DbKind) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut pending = Pending::default();
    let mut blocks = Blocks::new(kind);
    let mut on_delimiter_line = false;
    for token in tokens {
        let range = token.range.clone();
        match token.kind {
            TokenKind::Delimiter if blocks.ends_statement() => {
                spans.extend(pending.take(text, range.end));
                blocks = Blocks::new(kind);
                on_delimiter_line = true;
            }
            TokenKind::DelimiterCommand => pending = Pending::default(),
            TokenKind::BatchSeparator => {
                spans.extend(pending.take(text, range.end));
                blocks = Blocks::new(kind);
                on_delimiter_line = true;
            }
            TokenKind::Whitespace => {
                if text[range].contains(['\n', '\r']) {
                    on_delimiter_line = false;
                }
            }
            // A comment on the line of the last delimiter belongs to the statement before.
            TokenKind::LineComment | TokenKind::BlockComment => {
                if !on_delimiter_line {
                    pending.push(range, false);
                }
            }
            _ => {
                blocks.feed(token, text);
                pending.push(range, true);
                on_delimiter_line = false;
            }
        }
    }
    let end = pending.end;
    spans.extend(pending.take(text, end));
    spans
}

#[derive(Default)]
struct Pending {
    start: Option<usize>,
    end: usize,
    has_content: bool,
}

impl Pending {
    fn push(&mut self, range: Range<usize>, content: bool) {
        self.start.get_or_insert(range.start);
        self.end = range.end;
        self.has_content |= content;
    }

    /// An unterminated string or comment runs to the end of the text, trailing newline included.
    fn take(&mut self, text: &str, end: usize) -> Option<Span> {
        let pending = std::mem::take(self);
        let start = pending.start.filter(|_| pending.has_content)?;
        let body = text[start..pending.end].trim_end();
        Some(Span {
            statement: Statement {
                range: start..start + body.len(),
            },
            end,
        })
    }
}

/// Blocks whose `;` does not end the statement.
enum Blocks {
    None,
    Postgres(PgRoutine),
    Sqlite(SqliteTrigger),
    SqlServer(TsqlBlocks),
}

impl Blocks {
    fn new(kind: DbKind) -> Self {
        match kind {
            DbKind::Postgres => Self::Postgres(PgRoutine::default()),
            DbKind::MySql => Self::None,
            DbKind::Sqlite => Self::Sqlite(SqliteTrigger::Start),
            DbKind::SqlServer => Self::SqlServer(TsqlBlocks::default()),
        }
    }

    /// Called on a delimiter; a delimiter that does not end the statement is fed as content.
    fn ends_statement(&mut self) -> bool {
        match self {
            Self::None => true,
            Self::Postgres(routine) => routine.begin_depth == 0,
            Self::Sqlite(trigger) => {
                *trigger = trigger.next(SqliteToken::Semi);
                *trigger == SqliteTrigger::Start
            }
            Self::SqlServer(blocks) => blocks.ends_at_delimiter(),
        }
    }

    fn feed(&mut self, token: &Token, text: &str) {
        match self {
            Self::None => {}
            Self::Postgres(routine) => routine.feed(token, text),
            Self::Sqlite(trigger) => {
                if token.kind != TokenKind::Delimiter {
                    *trigger = trigger.next(SqliteToken::of(token, text));
                }
            }
            Self::SqlServer(blocks) => {
                if token.kind == TokenKind::Word {
                    blocks.feed_word(&text[token.range.clone()].to_ascii_lowercase());
                }
            }
        }
    }
}

/// `CREATE`, `ALTER` or `CREATE OR ALTER` of a procedure, function, trigger or view runs to the
/// next `GO`; elsewhere `BEGIN … END` (`TRY`, `CATCH` too) and `CASE … END` hold their `;`.
/// `BEGIN TRAN` opens no block, `END CONVERSATION` closes none.
#[derive(Default)]
struct TsqlBlocks {
    words: usize,
    head: TsqlHead,
    routine: bool,
    depth: usize,
    after_begin: bool,
    after_end: bool,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum TsqlHead {
    #[default]
    Other,
    Create,
    CreateOr,
    CreateOrAlter,
}

impl TsqlBlocks {
    const ROUTINES: [&str; 5] = ["proc", "procedure", "function", "trigger", "view"];
    /// After `BEGIN`, these make a statement, not a block.
    const NOT_BLOCKS: [&str; 5] = [
        "tran",
        "transaction",
        "distributed",
        "dialog",
        "conversation",
    ];

    fn ends_at_delimiter(&mut self) -> bool {
        if std::mem::take(&mut self.after_begin) {
            self.depth += 1;
        }
        self.after_end = false;
        !self.routine && self.depth == 0
    }

    fn feed_word(&mut self, word: &str) {
        let index = self.words;
        self.words += 1;
        match (index, self.head, word) {
            (0, _, "create" | "alter") => self.head = TsqlHead::Create,
            (1, TsqlHead::Create, "or") => self.head = TsqlHead::CreateOr,
            (2, TsqlHead::CreateOr, "alter") => self.head = TsqlHead::CreateOrAlter,
            (1, TsqlHead::Create, word) | (3, TsqlHead::CreateOrAlter, word)
                if Self::ROUTINES.contains(&word) =>
            {
                self.routine = true;
            }
            _ => {}
        }
        if self.routine {
            return;
        }
        if std::mem::take(&mut self.after_begin) && !Self::NOT_BLOCKS.contains(&word) {
            self.depth += 1;
        }
        if std::mem::take(&mut self.after_end) && word == "conversation" {
            self.depth += 1;
        }
        match word {
            "begin" => self.after_begin = true,
            "case" => self.depth += 1,
            "end" if self.depth > 0 => {
                self.depth -= 1;
                self.after_end = true;
            }
            _ => {}
        }
    }
}

/// psql's rule for `CREATE [OR REPLACE] FUNCTION|PROCEDURE … BEGIN ATOMIC … END`: inside such
/// a statement, outside parentheses, `BEGIN` and `CASE` open a block and `END` closes one.
#[derive(Default)]
struct PgRoutine {
    words: usize,
    head: [u8; 4],
    paren_depth: usize,
    begin_depth: usize,
}

impl PgRoutine {
    fn feed(&mut self, token: &Token, text: &str) {
        let word = &text[token.range.clone()];
        match token.kind {
            TokenKind::Other if word == "(" => self.paren_depth += 1,
            TokenKind::Other if word == ")" => {
                self.paren_depth = self.paren_depth.saturating_sub(1)
            }
            TokenKind::Word => self.feed_word(&word.to_ascii_lowercase()),
            _ => {}
        }
    }

    fn feed_word(&mut self, word: &str) {
        if self.words < self.head.len()
            && matches!(word, "create" | "or" | "replace" | "function" | "procedure")
        {
            self.head[self.words] = word.as_bytes()[0];
        }
        self.words += 1;
        let routine = matches!(
            self.head,
            [b'c', b'f' | b'p', ..] | [b'c', b'o', b'r', b'f' | b'p']
        );
        if !routine || self.paren_depth > 0 {
            return;
        }
        match word {
            "begin" => self.begin_depth += 1,
            "case" if self.begin_depth > 0 => self.begin_depth += 1,
            "end" => self.begin_depth = self.begin_depth.saturating_sub(1),
            _ => {}
        }
    }
}

/// The state machine of SQLite's `sqlite3_complete()`: inside `CREATE TRIGGER`, only a `;`
/// right after `END` that itself follows a `;` ends the statement.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SqliteTrigger {
    Start,
    Normal,
    Explain,
    Create,
    Trigger,
    Semi,
    End,
}

#[derive(Clone, Copy)]
enum SqliteToken {
    Semi,
    Other,
    Explain,
    Create,
    Temp,
    Trigger,
    End,
}

impl SqliteToken {
    fn of(token: &Token, text: &str) -> Self {
        if token.kind != TokenKind::Word {
            return Self::Other;
        }
        let word = &text[token.range.clone()];
        let is = |keyword: &str| word.eq_ignore_ascii_case(keyword);
        if is("explain") {
            Self::Explain
        } else if is("create") {
            Self::Create
        } else if is("temp") || is("temporary") {
            Self::Temp
        } else if is("trigger") {
            Self::Trigger
        } else if is("end") {
            Self::End
        } else {
            Self::Other
        }
    }
}

impl SqliteTrigger {
    fn next(self, token: SqliteToken) -> Self {
        use SqliteToken as T;
        use SqliteTrigger as S;
        match (self, token) {
            (S::Trigger | S::Semi, T::Semi) => S::Semi,
            (_, T::Semi) => S::Start,
            (S::Start, T::Explain) => S::Explain,
            (S::Start | S::Explain, T::Create) => S::Create,
            (S::Explain, T::Other) => S::Explain,
            (S::Create, T::Temp) => S::Create,
            (S::Create, T::Trigger) => S::Trigger,
            (S::Semi, T::End) => S::End,
            (S::Trigger | S::Semi | S::End, _) => S::Trigger,
            _ => S::Normal,
        }
    }
}
