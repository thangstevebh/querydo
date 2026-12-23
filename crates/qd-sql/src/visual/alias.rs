use std::collections::HashSet;

use super::kind::Target;
use super::model::{Condition, FieldValue, Group, Query, SourceId};
use crate::{TokenKind, is_reserved, tokenize};

/// PostgreSQL cuts a longer name to this many bytes.
const MAX_ALIAS: usize = 63;

/// Why an alias cannot be used (5.4 j).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AliasProblem {
    Empty,
    /// Not `[A-Za-z_][A-Za-z0-9_]*`: an alias is never quoted.
    Invalid,
    TooLong,
    /// A reserved word of the database.
    Reserved,
    /// Another box has it, case aside.
    Taken,
}

/// Whether `alias` can stand unquoted on `target`; whether another box has it is not checked.
pub fn check_alias(alias: &str, target: &Target) -> Result<(), AliasProblem> {
    let mut chars = alias.chars();
    let Some(first) = chars.next() else {
        return Err(AliasProblem::Empty);
    };
    let plain = (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !plain {
        Err(AliasProblem::Invalid)
    } else if alias.len() > MAX_ALIAS {
        Err(AliasProblem::TooLong)
    } else if is_reserved(alias, target.kind()) {
        Err(AliasProblem::Reserved)
    } else {
        Ok(())
    }
}

/// The alias a new box of `table` gets: the first letter of each part of the name
/// (`order_items` → `oi`, `OrderItems` → `oi`), with a number when taken or reserved (`o2`).
pub fn next_alias(query: &Query, table: &str, target: &Target) -> String {
    let taken = aliases(query);
    let mut base: String = parts(table)
        .filter_map(|part| part.chars().next())
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .take(MAX_ALIAS - 4)
        .collect();
    if base.is_empty() {
        base.push('t');
    } else if base.starts_with(|c: char| c.is_ascii_digit()) {
        base.insert(0, 't');
    }
    let free = |alias: &str| {
        !taken.contains(&alias.to_ascii_lowercase()) && check_alias(alias, target).is_ok()
    };
    if free(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}{n}"))
        .find(|alias| free(alias))
        .unwrap_or(base)
}

/// Gives box `id` the alias `alias`, and changes the old one where Custom conditions and
/// computed columns use it: a word equal to it, case aside, right before a `.`, outside strings
/// and comments. Nothing changes when the alias cannot be used, or no box is `id`.
pub fn rename_alias(
    query: &mut Query,
    id: SourceId,
    alias: &str,
    target: &Target,
) -> Result<(), AliasProblem> {
    check_alias(alias, target)?;
    let mut old = None;
    let mut taken = false;
    query.each_query(&mut |query| {
        for source in &query.sources {
            if source.id == id {
                old = Some(source.alias.clone());
            } else if source.alias.eq_ignore_ascii_case(alias) {
                taken = true;
            }
        }
    });
    if taken {
        return Err(AliasProblem::Taken);
    }
    let Some(old) = old else {
        return Ok(());
    };
    query.each_query_mut(&mut |query| {
        if let Some(source) = query.source_mut(id) {
            source.alias = alias.to_owned();
        }
        if old.is_empty() {
            return;
        }
        for field in &mut query.fields {
            if let FieldValue::Expression(text) = &mut field.value {
                *text = renamed(text, &old, alias, target);
            }
        }
        for join in &mut query.joins {
            rename_in(&mut join.on, &old, alias, target);
        }
        rename_in(&mut query.filter, &old, alias, target);
    });
    Ok(())
}

/// Every alias of the tree, in lower case.
fn aliases(query: &Query) -> HashSet<String> {
    let mut all = HashSet::new();
    query.each_query(&mut |query| {
        for source in &query.sources {
            all.insert(source.alias.to_ascii_lowercase());
        }
    });
    all
}

/// The parts of a name: split at anything not a letter or digit, and before a capital that
/// follows a small letter or digit.
fn parts(name: &str) -> impl Iterator<Item = &str> {
    let mut starts = Vec::new();
    let mut previous: Option<char> = None;
    for (at, c) in name.char_indices() {
        let word = c.is_alphanumeric();
        let start = match previous {
            None => word,
            Some(before) => {
                word && (!before.is_alphanumeric()
                    || (c.is_uppercase() && (before.is_lowercase() || before.is_ascii_digit())))
            }
        };
        if start {
            starts.push(at);
        }
        previous = Some(c);
    }
    starts.into_iter().map(move |at| &name[at..])
}

/// Conditions of this query only: a Has rows in is a query of its own, renamed on its own.
fn rename_in(group: &mut Group, old: &str, new: &str, target: &Target) {
    for item in &mut group.items {
        match item {
            Condition::Custom(text) => *text = renamed(text, old, new, target),
            Condition::Group(inner) => rename_in(inner, old, new, target),
            Condition::Test { .. } | Condition::Exists { .. } => {}
        }
    }
}

fn renamed(text: &str, old: &str, new: &str, target: &Target) -> String {
    let tokens = tokenize(text, target.kind());
    let is_dot = |at: usize| {
        tokens.get(at).is_some_and(|token| {
            token.kind == TokenKind::Other && &text[token.range.clone()] == "."
        })
    };
    let mut out = String::with_capacity(text.len());
    for (at, token) in tokens.iter().enumerate() {
        let piece = &text[token.range.clone()];
        let qualifier = token.kind == TokenKind::Word
            && piece.eq_ignore_ascii_case(old)
            && is_dot(at + 1)
            && !(at > 0 && is_dot(at - 1));
        out.push_str(if qualifier { new } else { piece });
    }
    out
}
