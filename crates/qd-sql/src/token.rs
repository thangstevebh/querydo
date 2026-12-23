use std::ops::Range;

use qd_core::DbKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Whitespace,
    LineComment,
    BlockComment,
    /// MySQL `/*! … */` and MariaDB `/*M! … */`: the server runs what is inside.
    ExecutableComment,
    String,
    QuotedIdentifier,
    Word,
    Number,
    /// `;`, or whatever MySQL's `DELIMITER` command set.
    Delimiter,
    /// A MySQL client `DELIMITER …` line. It is never sent to the server.
    DelimiterCommand,
    /// SQL Server `GO`, alone on its line with an optional count (`GO 5`): the end of a batch for
    /// `sqlcmd` and SSMS. It is never sent to the server.
    BatchSeparator,
    Other,
}

impl TokenKind {
    /// Whitespace and plain comments: tokens that carry nothing for the server to run.
    pub fn is_trivia(self) -> bool {
        matches!(
            self,
            Self::Whitespace | Self::LineComment | Self::BlockComment
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub range: Range<usize>,
}

/// Tokens cover the whole text, in order, with no gaps. An unterminated string, comment or
/// quoted identifier runs to the end of the text.
pub fn tokenize(text: &str, kind: DbKind) -> Vec<Token> {
    tokenize_with_delimiter(text, kind, ";")
}

/// [`tokenize`] one token at a time, for a caller that stops early.
pub(crate) fn tokens(text: &str, kind: DbKind) -> impl Iterator<Item = Token> + '_ {
    lexer(text, kind, ";")
}

/// For a MySQL statement lexed on its own, with the delimiter in effect where it came from.
pub(crate) fn tokenize_with_delimiter(text: &str, kind: DbKind, delimiter: &str) -> Vec<Token> {
    lexer(text, kind, delimiter).collect()
}

fn lexer<'a>(text: &'a str, kind: DbKind, delimiter: &str) -> Lexer<'a> {
    Lexer {
        text,
        kind,
        pos: 0,
        delimiter: delimiter.to_owned(),
        statement_has_content: false,
    }
}

/// The delimiter a `DELIMITER …` command sets; `None` leaves it as it was.
pub(crate) fn delimiter_argument(command: &str) -> Option<&str> {
    command
        .get(DELIMITER_COMMAND.len()..)?
        .split_whitespace()
        .next()
}

const DELIMITER_COMMAND: &str = "delimiter";

struct Lexer<'a> {
    text: &'a str,
    kind: DbKind,
    pos: usize,
    delimiter: String,
    /// The MySQL client only takes `DELIMITER` between statements.
    statement_has_content: bool,
}

impl Iterator for Lexer<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        if self.pos >= self.text.len() {
            return None;
        }
        let start = self.pos;
        let kind = self.lex();
        debug_assert!(self.pos > start, "the lexer must always advance");
        match kind {
            TokenKind::Delimiter => self.statement_has_content = false,
            TokenKind::DelimiterCommand => {}
            kind if !kind.is_trivia() => self.statement_has_content = true,
            _ => {}
        }
        Some(Token {
            kind,
            range: start..self.pos,
        })
    }
}

impl<'a> Lexer<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn eat_while(&mut self, keep: impl Fn(char) -> bool) {
        while self.peek().is_some_and(&keep) {
            self.bump();
        }
    }

    fn lex(&mut self) -> TokenKind {
        let mysql = self.kind == DbKind::MySql;
        let sqlserver = self.kind == DbKind::SqlServer;
        if sqlserver
            && self.rest().starts_with(['g', 'G'])
            && self.at_line_start()
            && let Some(len) = batch_separator_len(self.rest())
        {
            self.pos += len;
            return TokenKind::BatchSeparator;
        }
        if mysql {
            if !self.statement_has_content && self.at_line_start() && self.delimiter_command() {
                return TokenKind::DelimiterCommand;
            }
            if self.at_delimiter() {
                self.pos += self.delimiter.len();
                return TokenKind::Delimiter;
            }
        }
        let rest = self.rest();
        let c = self
            .bump()
            .expect("lex is called before the end of the text");
        match c {
            ';' if !mysql => TokenKind::Delimiter,
            c if is_space(c) => {
                self.eat_while(is_space);
                TokenKind::Whitespace
            }
            '-' if rest.starts_with("--") && self.dash_comment(&rest[2..]) => {
                self.eat_while(|c| c != '\n' && c != '\r');
                TokenKind::LineComment
            }
            '#' if mysql => {
                self.eat_while(|c| c != '\n' && c != '\r');
                TokenKind::LineComment
            }
            '/' if rest.starts_with("/*") => self.block_comment(rest),
            '\'' => {
                self.quoted('\'', mysql);
                TokenKind::String
            }
            '"' if mysql => {
                self.quoted('"', true);
                TokenKind::String
            }
            '"' => {
                self.quoted('"', false);
                TokenKind::QuotedIdentifier
            }
            '`' if matches!(self.kind, DbKind::MySql | DbKind::Sqlite) => {
                self.quoted('`', false);
                TokenKind::QuotedIdentifier
            }
            '[' if self.kind == DbKind::Sqlite => {
                self.eat_while(|c| c != ']');
                self.bump();
                TokenKind::QuotedIdentifier
            }
            '[' if sqlserver => {
                self.quoted(']', false);
                TokenKind::QuotedIdentifier
            }
            '$' if self.kind == DbKind::Postgres => self.dollar(rest),
            c if sqlserver && is_money(c, &rest[c.len_utf8()..]) => {
                self.eat_number(|c| c.is_ascii_digit() || c == '.');
                TokenKind::Number
            }
            c if c.is_ascii_digit() => {
                self.number();
                TokenKind::Number
            }
            c if self.is_word_start(c) => self.word(c),
            _ => TokenKind::Other,
        }
    }

    fn at_delimiter(&self) -> bool {
        self.rest().starts_with(self.delimiter.as_str())
    }

    fn at_line_start(&self) -> bool {
        self.text[..self.pos]
            .rsplit(['\n', '\r'])
            .next()
            .is_none_or(|line| line.chars().all(|c| c == ' ' || c == '\t'))
    }

    /// `DELIMITER <text>` up to the end of the line. Without an argument the delimiter stays.
    fn delimiter_command(&mut self) -> bool {
        let rest = self.rest();
        let Some(word) = rest.get(..DELIMITER_COMMAND.len()) else {
            return false;
        };
        if !word.eq_ignore_ascii_case(DELIMITER_COMMAND) {
            return false;
        }
        let after = &rest[DELIMITER_COMMAND.len()..];
        if after.chars().next().is_some_and(|c| !c.is_whitespace()) {
            return false;
        }
        let line_end = rest.find(['\n', '\r']).unwrap_or(rest.len());
        if let Some(delimiter) = delimiter_argument(&rest[..line_end]) {
            self.delimiter = delimiter.to_owned();
        }
        self.pos += line_end;
        true
    }

    /// MySQL needs whitespace or a control character after `--`; otherwise `5--1` is arithmetic.
    fn dash_comment(&self, after_dashes: &str) -> bool {
        self.kind != DbKind::MySql
            || after_dashes
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || c.is_control())
    }

    fn block_comment(&mut self, rest: &str) -> TokenKind {
        let executable =
            self.kind == DbKind::MySql && (rest.starts_with("/*!") || rest.starts_with("/*M!"));
        let nested = matches!(self.kind, DbKind::Postgres | DbKind::SqlServer);
        self.bump();
        let mut depth = 1;
        while !self.rest().is_empty() {
            if self.rest().starts_with("*/") {
                self.pos += 2;
                depth -= 1;
                if depth == 0 {
                    break;
                }
            } else if nested && self.rest().starts_with("/*") {
                self.pos += 2;
                depth += 1;
            } else {
                self.bump();
            }
        }
        if executable {
            TokenKind::ExecutableComment
        } else {
            TokenKind::BlockComment
        }
    }

    /// After the opening quote. A doubled quote stands for itself.
    fn quoted(&mut self, quote: char, backslash_escapes: bool) {
        while let Some(c) = self.bump() {
            if backslash_escapes && c == '\\' {
                self.bump();
            } else if c == quote {
                if self.peek() != Some(quote) {
                    return;
                }
                self.bump();
            }
        }
    }

    /// `$$…$$` or `$tag$…$tag$`; `$1` is a parameter and opens nothing.
    fn dollar(&mut self, rest: &str) -> TokenKind {
        let Some(tag_len) = dollar_tag_len(rest) else {
            self.eat_while(|c| c.is_ascii_digit());
            return TokenKind::Other;
        };
        let tag = &rest[..tag_len];
        self.pos += tag_len - 1;
        match self.rest().find(tag) {
            Some(offset) => self.pos += offset + tag_len,
            None => self.pos = self.text.len(),
        }
        TokenKind::String
    }

    /// After the first digit. A number ends where the server ends it, so a word glued to it is a
    /// word: `1delete from t` deletes on SQL Server.
    fn number(&mut self) {
        let sqlserver = self.kind == DbKind::SqlServer;
        let based = self.text[..self.pos].ends_with('0')
            && self.rest().starts_with(|c: char| match c {
                'x' | 'X' => true,
                'b' | 'B' | 'o' | 'O' => !sqlserver,
                _ => false,
            });
        if based {
            self.bump();
            self.eat_number(|c| c.is_ascii_hexdigit() || (!sqlserver && is_word_continue(c)));
            return;
        }
        let digit = |c: char| c.is_ascii_digit() || (c == '_' && !sqlserver);
        self.eat_number(digit);
        // `1st` is a name in MySQL, and `1e5` a number.
        if self.kind == DbKind::MySql && !self.at_exponent() && !self.rest().starts_with('.') {
            self.eat_number(is_word_continue);
            return;
        }
        if self.rest().starts_with('.') && !self.rest().starts_with("..") && !self.stops_word() {
            self.bump();
            self.eat_number(digit);
        }
        if self.at_exponent() && !self.stops_word() {
            self.bump();
            if self.rest().starts_with(['+', '-']) {
                self.bump();
            }
            self.eat_number(digit);
        }
    }

    fn eat_number(&mut self, keep: impl Fn(char) -> bool) {
        while self.peek().is_some_and(&keep) && !self.stops_word() {
            self.bump();
        }
    }

    /// SQL Server reads `1e` as a number of its own.
    fn at_exponent(&self) -> bool {
        let Some(after) = self.rest().strip_prefix(['e', 'E']) else {
            return false;
        };
        self.kind == DbKind::SqlServer
            || after
                .strip_prefix(['+', '-'])
                .unwrap_or(after)
                .starts_with(|c: char| c.is_ascii_digit())
    }

    fn word(&mut self, first: char) -> TokenKind {
        if self.kind == DbKind::Postgres && matches!(first, 'e' | 'E') && self.peek() == Some('\'')
        {
            self.bump();
            self.quoted('\'', true);
            return TokenKind::String;
        }
        if self.kind == DbKind::SqlServer && matches!(first, 'n' | 'N') && self.peek() == Some('\'')
        {
            self.bump();
            self.quoted('\'', false);
            return TokenKind::String;
        }
        let sqlserver = self.kind == DbKind::SqlServer;
        while self.peek().is_some_and(|c| {
            (is_word_continue(c) || (sqlserver && matches!(c, '@' | '#'))) && !self.stops_word()
        }) {
            self.bump();
        }
        TokenKind::Word
    }

    /// With `DELIMITER $$`, `END$$` must end at `END`, as in the MySQL client.
    fn stops_word(&self) -> bool {
        self.kind == DbKind::MySql && self.at_delimiter()
    }

    /// SQL Server: `@variable`, `@@SPID`, `#temp`, `##global` are names too.
    fn is_word_start(&self, c: char) -> bool {
        c == '_'
            || c.is_alphabetic()
            || (!c.is_ascii() && !is_space(c))
            || (c == '$' && self.kind != DbKind::Postgres)
            || (matches!(c, '@' | '#') && self.kind == DbKind::SqlServer)
    }
}

/// `GO` and its count at the start of `line`, when the rest of the line holds only whitespace or a
/// `--` comment.
fn batch_separator_len(line: &str) -> Option<usize> {
    if !line.get(..2)?.eq_ignore_ascii_case("go") {
        return None;
    }
    let after_go = &line[2..];
    let spaces = after_go.len() - after_go.trim_start_matches([' ', '\t']).len();
    let digits = after_go[spaces..]
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count();
    let len = if digits > 0 && spaces > 0 {
        2 + spaces + digits
    } else {
        2
    };
    let tail = line[len..].trim_start_matches([' ', '\t']);
    (tail.is_empty() || tail.starts_with(['\n', '\r']) || tail.starts_with("--")).then_some(len)
}

/// Whether `c` starts a `money` constant of SQL Server: `$1.50`, `£5`, or `€` alone, which is 0.
/// `$` before a letter is a pseudocolumn (`$action`).
fn is_money(c: char, after: &str) -> bool {
    match c {
        '$' => after.starts_with(|c: char| c.is_ascii_digit() || c == '.'),
        '¢'..='¥'
        | '৲'
        | '৳'
        | '฿'
        | '៛'
        | '₠'..='₱'
        | '﷼'
        | '﹩'
        | '＄'
        | '￠'
        | '￡'
        | '￥'
        | '￦' => true,
        _ => false,
    }
}

fn is_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn is_word_continue(c: char) -> bool {
    c == '_' || c == '$' || c.is_alphanumeric() || (!c.is_ascii() && !is_space(c))
}

/// Length of `$tag$` at the start of `rest`, both dollars included.
fn dollar_tag_len(rest: &str) -> Option<usize> {
    let body = &rest[1..];
    let mut chars = body.char_indices();
    match chars.next()? {
        (_, '$') => return Some(2),
        (_, c) if c.is_ascii_digit() || !(c == '_' || c.is_alphabetic() || !c.is_ascii()) => {
            return None;
        }
        _ => {}
    }
    for (i, c) in chars {
        if c == '$' {
            return Some(i + 2);
        }
        if !(c == '_' || c.is_alphanumeric() || (!c.is_ascii() && !is_space(c))) {
            return None;
        }
    }
    None
}
