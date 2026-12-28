//! Suggestions in the editor. Names come from the `Metadata` cache the schema tree reads; what is
//! missing is read in the background. The menu is the app's own: the icons, the kind of each name
//! and the line under the list are not in gpui-component's menu. The FILTER field of a collection
//! has the same menu, with the words of Qdrant and the payload keys, whose places `json_suggest`
//! knows, or with the keys of its documents, whose places their driver knows. So have the fields of
//! a visual query that take SQL, with the boxes of the canvas in place of the server's names.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{
    EditorState, Enter, Escape, IndentInline, InputEditsEvent, InputEvent, MoveDown, MovePageDown,
    MovePageUp, MoveUp, Rope,
};
use gpui_kit::*;
use qd_core::{
    ColumnInfo, DbKind, DocumentColumn, Error, Name, NamesAt, NamespaceKind, RelationKind,
};
use qd_engine::{Catalog, DocumentTexts, Load, Metadata};
use qd_sql::{
    Candidate, CandidateKind, Context as Expect, Offered, Place, QuoteReason, RANK_LIMIT,
    RelationRef,
};
use qd_store::{ConnectionId, SavedConnection};
use rust_i18n::t;

use crate::ShowSuggestions;
use crate::bridge::EngineBridge;
use crate::catalogs::Catalogs;
use crate::connect;
use crate::json_suggest::{self, Place as JsonPlace};
use crate::tree;
use crate::window::PAGE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    Column,
    KeyColumn,
    Table,
    View,
    Namespace,
    /// A box of the canvas, by its short name: its columns come next.
    CanvasBox,
    Keyword,
    /// Of a pipeline.
    Stage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub label: String,
    /// What Enter puts in the editor: the name quoted where the dialect needs it.
    pub insert: String,
    pub kind: ItemKind,
    /// The column's type, or what kind of name it is.
    pub note: String,
    /// The line under the list while the item is selected.
    pub detail: String,
}

/// A read asked of the engine; columns one relation at a time, so a relation that turns out not
/// to exist is not asked again.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ask {
    Namespaces,
    Relations(String),
    Columns(String, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
    Namespaces,
    Relations(String),
    /// Every missing relation of a namespace in one read.
    Columns(String, Vec<String>),
}

#[derive(Debug, Clone)]
pub enum Status {
    Ready,
    /// No metadata connection: keywords only, and Cmd+I connects.
    NotConnected,
    Connecting,
    ConnectFailed(SharedString),
    Loading(Loading),
    Failed(Failure, Error),
    /// A collection no point of which is read yet: its keys come with them.
    KeysAfterRead,
    /// As [`Status::KeysAfterRead`], of documents.
    KeysAfterDocuments,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loading {
    Namespaces,
    Tables(String),
    Columns(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    Namespaces,
    Tables(String),
    Columns(String),
}

/// A box of the canvas a field of it can name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasBox {
    pub alias: String,
    /// Its table; none for a subquery.
    pub table: Option<String>,
    /// In the order the box lists them.
    pub columns: Vec<BoxColumn>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxColumn {
    pub name: String,
    /// The server's name of its type.
    pub type_name: String,
    pub primary_key: bool,
}

/// What the fields of a canvas that take SQL are suggested.
pub struct CanvasNames {
    pub boxes: Vec<CanvasBox>,
    /// Asked only which server it is, for the keywords.
    pub connection: Option<ConnectionId>,
}

/// What a suggestion at the cursor reads; owned, so it is worked out off the main thread.
pub struct Query {
    pub text: Rope,
    pub cursor: usize,
    pub kind: DbKind,
    /// As the server named itself at the metadata connection's last connect: MySQL and MariaDB are
    /// offered their own keywords.
    pub product: Option<String>,
    pub catalog: Option<Arc<Catalog>>,
    pub connected: bool,
    pub connecting: bool,
    pub asked: HashSet<Ask>,
    /// The names of a field of a canvas; the catalog is not read for it.
    pub boxes: Option<Arc<Vec<CanvasBox>>>,
}

pub struct Found {
    /// The word a chosen item replaces.
    pub replace: Range<usize>,
    pub typed: String,
    /// The menu shows without Cmd+I: the cursor wants a table or column name, or a word is being
    /// typed where a keyword goes.
    pub auto: bool,
    /// What was typed is a whole keyword and nothing offered is longer: the menu stays shut, so
    /// Enter makes a new line.
    pub complete: bool,
    /// Only a keyword goes at the cursor: a name typed there (an alias, a new column) is not
    /// replaced by Enter.
    pub keyword_place: bool,
    pub items: Vec<Item>,
    pub status: Status,
    pub wants: Vec<Want>,
}

/// What to offer at the cursor; `None` in a string, a comment, a quoted name or a number.
pub fn find(query: &Query) -> Option<Found> {
    let text = query.text.to_string();
    let completion = qd_sql::completion_context(&text, query.cursor, query.kind);
    let cursor = query.cursor.min(text.len()).max(completion.replace.start);
    let typed = text
        .get(completion.replace.start..cursor)
        .unwrap_or_default()
        .to_owned();
    let mut found = Found {
        replace: completion.replace,
        typed,
        auto: false,
        complete: false,
        keyword_place: false,
        items: Vec::new(),
        status: Status::Ready,
        wants: Vec::new(),
    };
    let offered = qd_sql::offered(query.kind, query.product.as_deref());
    let context = match completion.context {
        Expect::None => return None,
        Expect::Keyword { start } => {
            let place = if start { Place::Start } else { Place::Clause };
            found.auto = !found.typed.is_empty();
            found.keyword_place = true;
            found.items = ranked(&found.typed, keyword_items(offered, place, &found.typed));
            found.complete = complete(&found.typed, &found.items);
            return Some(found);
        }
        context => context,
    };
    found.auto = true;
    if let Some(boxes) = &query.boxes {
        let next = text[found.replace.end..].chars().next();
        let field = text.strip_prefix(CANVAS_PREFIX).unwrap_or(&text);
        found.items = canvas_items(
            boxes,
            context,
            field,
            next,
            &found.typed,
            query.kind,
            offered,
        );
        // A column goes in with its box's name, so one named as a keyword is still to be chosen.
        let lower = found.typed.to_lowercase();
        found.complete = complete(&found.typed, &found.items)
            && !boxes
                .iter()
                .flat_map(|of| &of.columns)
                .any(|column| column.name.to_lowercase().starts_with(&lower));
        return Some(found);
    }
    let catalog = match &query.catalog {
        Some(catalog) if query.connected => catalog,
        _ => {
            found.status = if query.connecting {
                Status::Connecting
            } else {
                Status::NotConnected
            };
            found.items = ranked(
                &found.typed,
                keyword_items(offered, Place::Clause, &found.typed),
            );
            found.complete = complete(&found.typed, &found.items);
            return Some(found);
        }
    };
    let mut names = Names {
        catalog,
        kind: query.kind,
        asked: &query.asked,
        wants: Vec::new(),
        columns: BTreeMap::new(),
        loading: None,
        failure: None,
    };
    let items = match context {
        Expect::Relation { namespace } => ranked(&found.typed, names.relation_items(namespace)),
        Expect::Column {
            qualifier,
            relations,
        } => {
            let in_order = qualifier.is_some() && found.typed.is_empty();
            let mut items = names.column_items(qualifier.as_deref(), &relations);
            if qualifier.is_none() {
                items.extend(keyword_items(offered, Place::Clause, &found.typed));
            }
            if in_order {
                // Nothing typed after `alias.`: the table's own order.
                let mut seen = HashSet::new();
                items.retain(|item| seen.insert(item.label.clone()));
                items.truncate(RANK_LIMIT);
                items
            } else {
                ranked(&found.typed, items)
            }
        }
        Expect::Keyword { .. } | Expect::None => Vec::new(),
    };
    found.complete = complete(&found.typed, &items);
    found.items = items;
    found.wants = names.wants();
    found.status = match (names.failure, names.loading) {
        (Some((failure, error)), _) => Status::Failed(failure, error),
        (None, Some(loading)) => Status::Loading(loading),
        (None, None) => Status::Ready,
    };
    Some(found)
}

/// What the boxes of a canvas offer: after `o.` the columns of `o` in its own order, elsewhere the
/// short names, then the columns written with theirs, then the keywords.
fn canvas_items(
    boxes: &[CanvasBox],
    context: Expect,
    field: &str,
    next: Option<char>,
    typed: &str,
    kind: DbKind,
    offered: Offered,
) -> Vec<Item> {
    let qualifier = match context {
        Expect::Column { qualifier, .. } => qualifier,
        // `extract(year from o.placed_at)`: with no `select` in the field, `from` is a function's.
        Expect::Relation { namespace } if !has_word(field, "select") => namespace,
        _ => return Vec::new(),
    };
    if let Some(qualifier) = qualifier {
        let named = boxes
            .iter()
            .find(|of| of.alias.eq_ignore_ascii_case(&qualifier));
        let columns = named.into_iter().flat_map(|of| {
            let columns = of.columns.iter();
            columns.map(|column| canvas_column(of, column, false, kind))
        });
        return if typed.is_empty() {
            columns.take(RANK_LIMIT).collect()
        } else {
            ranked(typed, columns.collect())
        };
    }
    let lower = typed.to_lowercase();
    let mut items: Vec<Item> = boxes
        .iter()
        .filter(|of| of.alias.to_lowercase().starts_with(&lower))
        .map(|of| canvas_box(of, next))
        .collect();
    if next == Some('.') {
        return items;
    }
    let columns = boxes.iter().flat_map(|of| {
        let columns = of.columns.iter();
        columns.map(|column| (column.name.clone(), canvas_column(of, column, true, kind)))
    });
    let words = keyword_items(offered, Place::Clause, typed)
        .into_iter()
        .map(|item| (item.label.clone(), item));
    if typed.is_empty() {
        items.extend(columns.chain(words).map(|(_, item)| item));
    } else {
        items.extend(ranked_by(typed, columns.chain(words)));
    }
    items.truncate(RANK_LIMIT);
    items
}

fn has_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|part| part.eq_ignore_ascii_case(word))
}

/// The canvas writes a short name bare, so it goes in bare.
fn canvas_box(of: &CanvasBox, next: Option<char>) -> Item {
    let dot = if next == Some('.') { "" } else { "." };
    Item {
        label: of.alias.clone(),
        insert: format!("{}{dot}", of.alias),
        kind: ItemKind::CanvasBox,
        note: match &of.table {
            Some(table) => table.clone(),
            None => t!("suggest.subquery").into_owned(),
        },
        detail: String::new(),
    }
}

/// With `named`, a column goes in as `o.total`, as the canvas writes it: two boxes may each have
/// one of that name.
fn canvas_column(of: &CanvasBox, column: &BoxColumn, named: bool, db: DbKind) -> Item {
    let (name, type_name) = (&column.name, &column.type_name);
    let kind = if column.primary_key {
        ItemKind::KeyColumn
    } else {
        ItemKind::Column
    };
    let detail = format!("{}.{name}", of.table.as_ref().unwrap_or(&of.alias));
    let mut item = name_item(name, kind, type_name, detail, db);
    if named {
        let quoted = item.insert != *name;
        item.label = format!("{}.{name}", of.alias);
        item.insert = format!("{}.{}", of.alias, item.insert);
        if quoted {
            item.note = t!("suggest.inserts", note = type_name, text = item.insert).into_owned();
        }
    }
    item
}

/// A payload key as the FILTER field is suggested it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterKey {
    pub name: String,
    /// `datetime · index`
    pub detail: String,
    /// As the server names it in a filter: `size.w`, `"día hábil"`.
    pub written: String,
}

/// What to offer at `cursor` of a filter in JSON, with the payload keys of [`FilterKeys`].
pub fn find_in_filter(
    text: &str,
    cursor: usize,
    keys: impl FnOnce() -> (Vec<FilterKey>, bool),
) -> Option<Found> {
    let at = json_suggest::at(text, cursor)?;
    let typed = text
        .get(at.word.start..cursor.clamp(at.word.start, at.word.end))
        .unwrap_or_default()
        .to_owned();
    let mut status = Status::Ready;
    let items = match at.place {
        JsonPlace::Words(words) => {
            let note = t!("suggest.keyword").into_owned();
            let items = words.into_iter().map(|word| Item {
                label: word.to_owned(),
                insert: word.to_owned(),
                kind: ItemKind::Keyword,
                note: note.clone(),
                detail: String::new(),
            });
            items.collect()
        }
        JsonPlace::Key => {
            let (keys, read) = keys();
            if !read {
                status = Status::KeysAfterRead;
            }
            keys.into_iter().map(key_item).collect()
        }
    };
    let items = if typed.is_empty() {
        items
    } else {
        ranked(&typed.replace("\\\"", ""), items)
    };
    Some(Found {
        replace: at.word,
        typed,
        auto: at.quoted && !items.is_empty(),
        complete: false,
        keyword_place: false,
        items,
        status,
        wants: Vec::new(),
    })
}

/// The texts of a tab of documents that have suggestions.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DocumentPart {
    Filter,
    Pipeline,
    /// Of many documents at once.
    Change,
}

/// What such a text is suggested.
pub struct DocumentKeys {
    pub part: DocumentPart,
    pub texts: DocumentTexts,
    /// Those a read of the tab found, with the line of each: `date · index`.
    pub keys: Vec<(DocumentColumn, String)>,
    /// Whether any document was read.
    pub read: bool,
}

impl DocumentKeys {
    fn at(self, text: &str, cursor: usize) -> Option<(NamesAt, Vec<Item>)> {
        let (columns, notes): (Vec<DocumentColumn>, Vec<String>) = self.keys.into_iter().unzip();
        let at = match self.part {
            DocumentPart::Filter => self.texts.names_in_filter(text, cursor, &columns),
            DocumentPart::Pipeline => self.texts.names_in_pipeline(text, cursor, &columns),
            DocumentPart::Change => self.texts.names_in_change(text, cursor, &columns),
        }?;
        let items = at.names.iter().map(|it| {
            let (label, kind, note) = match it.name {
                Name::Key(at) => (columns[at].name(), ItemKind::Column, notes[at].clone()),
                Name::Stage { name, does } => (name.to_owned(), ItemKind::Stage, does.to_owned()),
            };
            Item {
                insert: it.text.clone(),
                kind,
                note,
                detail: match it.text == label {
                    true => String::new(),
                    false => it.text.clone(),
                },
                label,
            }
        });
        let items = items.collect();
        Some((at, items))
    }
}

/// What to offer at `cursor` of a text about documents.
pub fn find_in_documents(text: &str, cursor: usize, known: DocumentKeys) -> Option<Found> {
    let read = known.read;
    let (at, items) = known.at(text, cursor)?;
    let stages = items.iter().any(|item| item.kind == ItemKind::Stage);
    // The name of every stage begins with a `$`.
    let items = match at.typed.is_empty() || (stages && at.typed == "$") {
        true => items,
        false => ranked(&at.typed, items),
    };
    let status = match read || stages {
        true => Status::Ready,
        false => Status::KeysAfterDocuments,
    };
    Some(Found {
        auto: !at.replace.is_empty() && !items.is_empty(),
        replace: at.replace,
        typed: at.typed,
        complete: false,
        keyword_place: false,
        items,
        status,
        wants: Vec::new(),
    })
}

/// What to offer in a field that holds one name: `text` is all of it.
fn find_name(text: &str, names: Vec<(String, String)>) -> Found {
    let items = names.into_iter().map(|(name, note)| Item {
        insert: name.clone(),
        label: name,
        kind: ItemKind::Column,
        note,
        detail: String::new(),
    });
    let items: Vec<Item> = match text.is_empty() {
        true => items.collect(),
        false => ranked(text, items.collect()),
    };
    // `Enter` on a name typed whole is for the form that the field is in.
    let complete = items.first().is_some_and(|item| item.label == text);
    Found {
        replace: 0..text.len(),
        typed: text.to_owned(),
        auto: !text.is_empty() && !items.is_empty(),
        complete,
        keyword_place: false,
        items,
        status: Status::Ready,
        wants: Vec::new(),
    }
}

/// The name of `item` as it goes in where the cursor is now.
fn insert_in_documents(
    text: &str,
    cursor: usize,
    known: DocumentKeys,
    item: &Item,
) -> Option<Insert> {
    let (at, items) = known.at(text, cursor)?;
    let same = |it: &Item| it.label == item.label && it.kind == item.kind;
    let chosen = items.iter().position(same)?;
    let chosen = at.names.into_iter().nth(chosen)?;
    Some(Insert {
        replace: at.replace,
        more: item.kind == ItemKind::Stage && chosen.text != item.label,
        text: chosen.text,
        select: chosen.select,
    })
}

fn key_item(key: FilterKey) -> Item {
    let quoted = key.written != key.name && key.written.starts_with('"');
    Item {
        note: if quoted {
            t!("suggest.inserts", note = key.detail, text = key.written).into_owned()
        } else {
            key.detail
        },
        detail: if quoted {
            t!("suggest.quoted_characters").into_owned()
        } else {
            String::new()
        },
        label: key.name,
        insert: key.written,
        kind: ItemKind::Column,
    }
}

/// The best first, at most [`RANK_LIMIT`], by `qd_sql::rank`; of those with one name and kind,
/// the first.
fn ranked(typed: &str, items: Vec<Item>) -> Vec<Item> {
    let mut seen = HashSet::new();
    let first = items
        .into_iter()
        .filter(|item| seen.insert((item.label.clone(), candidate_kind(item.kind))))
        .map(|item| (item.label.clone(), item));
    ranked_by(typed, first)
}

/// As [`ranked`], by the name beside each item; those of one name and kind stay in their order.
fn ranked_by(typed: &str, items: impl Iterator<Item = (String, Item)>) -> Vec<Item> {
    let mut by_candidate: HashMap<(String, CandidateKind), Vec<Item>> = HashMap::new();
    for (name, item) in items {
        let key = (name, candidate_kind(item.kind));
        by_candidate.entry(key).or_default().push(item);
    }
    let candidates = by_candidate
        .keys()
        .map(|(text, kind)| Candidate {
            text: text.clone(),
            kind: *kind,
        })
        .collect();
    qd_sql::rank(typed, candidates)
        .into_iter()
        .filter_map(|candidate| by_candidate.remove(&(candidate.text, candidate.kind)))
        .flatten()
        .take(RANK_LIMIT)
        .collect()
}

fn candidate_kind(kind: ItemKind) -> CandidateKind {
    match kind {
        ItemKind::Column | ItemKind::KeyColumn => CandidateKind::Column,
        ItemKind::Table | ItemKind::View | ItemKind::Namespace | ItemKind::CanvasBox => {
            CandidateKind::Relation
        }
        ItemKind::Keyword | ItemKind::Stage => CandidateKind::Keyword,
    }
}

/// The words, and the phrases of `place`, in the case being typed.
fn keyword_items(offered: Offered, place: Place, typed: &str) -> Vec<Item> {
    let lower = typed.chars().any(char::is_lowercase) && !typed.chars().any(char::is_uppercase);
    let note = t!("suggest.keyword").into_owned();
    let phrases = offered
        .phrases
        .iter()
        .filter(|phrase| phrase.place == place)
        .map(|phrase| phrase.text);
    offered
        .keywords
        .iter()
        .copied()
        .chain(phrases)
        .map(|keyword| Item {
            label: keyword.to_owned(),
            insert: if lower {
                keyword.to_lowercase()
            } else {
                keyword.to_owned()
            },
            kind: ItemKind::Keyword,
            note: note.clone(),
            detail: String::new(),
        })
        .collect()
}

/// `typed` is a keyword offered, and no item offered starts with it and goes on.
fn complete(typed: &str, items: &[Item]) -> bool {
    let typed = typed.to_lowercase();
    let mut whole = false;
    for item in items {
        let label = item.label.to_lowercase();
        if label == typed {
            whole |= item.kind == ItemKind::Keyword;
        } else if label.starts_with(&typed) {
            return false;
        }
    }
    whole
}

struct Names<'a> {
    catalog: &'a Catalog,
    kind: DbKind,
    asked: &'a HashSet<Ask>,
    wants: Vec<Want>,
    /// Missing relations by namespace, read together.
    columns: BTreeMap<String, Vec<String>>,
    loading: Option<Loading>,
    failure: Option<(Failure, Error)>,
}

impl Names<'_> {
    fn wants(&mut self) -> Vec<Want> {
        let mut wants = std::mem::take(&mut self.wants);
        for (namespace, relations) in std::mem::take(&mut self.columns) {
            wants.push(Want::Columns(namespace, relations));
        }
        wants
    }

    fn fail(&mut self, failure: Failure, error: Error) {
        if self.failure.is_none() {
            self.failure = Some((failure, error));
        }
    }

    fn wait(&mut self, loading: Loading) {
        match (&mut self.loading, loading) {
            (Some(Loading::Columns(names)), Loading::Columns(more)) => names.extend(more),
            (slot @ None, loading) => *slot = Some(loading),
            _ => {}
        }
    }

    /// Asks once; a part asked before and still not loaded is one the engine did not find.
    fn ask(&mut self, ask: Ask, loading: Loading) {
        if self.asked.contains(&ask) {
            return;
        }
        match &ask {
            Ask::Namespaces => self.wants.push(Want::Namespaces),
            Ask::Relations(namespace) => self.wants.push(Want::Relations(namespace.clone())),
            Ask::Columns(namespace, relation) => self
                .columns
                .entry(namespace.clone())
                .or_default()
                .push(relation.clone()),
        }
        self.wait(loading);
    }

    fn default_namespace(&mut self) -> Option<String> {
        match self.catalog.namespaces() {
            Load::Loaded(list) => list
                .iter()
                .find(|namespace| namespace.is_default)
                .map(|namespace| namespace.name.clone()),
            Load::Failed(error) => {
                self.fail(Failure::Namespaces, error);
                None
            }
            Load::Loading => {
                self.wait(Loading::Namespaces);
                None
            }
            Load::NotLoaded => {
                self.ask(Ask::Namespaces, Loading::Namespaces);
                None
            }
        }
    }

    /// The name as the catalog spells it: SQLite, and MySQL on macOS, ignore case.
    fn namespace_name(&self, name: &str) -> String {
        self.catalog
            .namespaces()
            .loaded()
            .and_then(|list| spelled(list.iter().map(|namespace| &namespace.name), name))
            .unwrap_or_else(|| name.to_owned())
    }

    fn relation_name(&self, namespace: &str, name: &str) -> String {
        self.catalog
            .relations(namespace)
            .loaded()
            .and_then(|list| spelled(list.iter().map(|relation| &relation.name), name))
            .unwrap_or_else(|| name.to_owned())
    }

    fn relation_items(&mut self, namespace: Option<String>) -> Vec<Item> {
        let mut items = Vec::new();
        let default = self.default_namespace();
        let namespace = match namespace {
            Some(namespace) => Some(self.namespace_name(&namespace)),
            None => {
                if let Some(list) = self.catalog.namespaces().loaded() {
                    for namespace in list.iter() {
                        items.push(self.namespace_item(&namespace.name));
                    }
                }
                default
            }
        };
        let Some(namespace) = namespace else {
            return items;
        };
        match self.catalog.relations(&namespace) {
            Load::Loaded(list) => {
                for relation in list.iter() {
                    let kind = match relation.kind {
                        RelationKind::View | RelationKind::MaterializedView => ItemKind::View,
                        RelationKind::Table | RelationKind::ForeignTable => ItemKind::Table,
                    };
                    let what = relation_word(relation.kind);
                    let mut detail = format!("{namespace}.{} · {what}", relation.name);
                    if let Some(comment) = &relation.comment {
                        detail.push_str(&format!(" · {comment}"));
                    }
                    items.push(self.item(&relation.name, kind, &what, detail));
                }
            }
            Load::Loading => self.wait(Loading::Tables(namespace)),
            Load::NotLoaded => self.ask(
                Ask::Relations(namespace.clone()),
                Loading::Tables(namespace),
            ),
            Load::Failed(error) => self.fail(Failure::Tables(namespace), error),
        }
        items
    }

    fn column_items(&mut self, qualifier: Option<&str>, relations: &[RelationRef]) -> Vec<Item> {
        let targets = match qualifier {
            Some(qualifier) => vec![target(qualifier, relations)],
            None => relations.to_vec(),
        };
        let default = self.default_namespace();
        let mut items = Vec::new();
        for target in targets {
            let namespace = match &target.namespace {
                Some(namespace) => self.namespace_name(namespace),
                None => match &default {
                    Some(namespace) => namespace.clone(),
                    None => continue,
                },
            };
            let relation = self.relation_name(&namespace, &target.name);
            let shown = if default.as_ref() == Some(&namespace) {
                relation.clone()
            } else {
                format!("{namespace}.{relation}")
            };
            let details = self.catalog.details(&namespace, &relation);
            let columns = match (self.catalog.columns(&namespace, &relation), &details) {
                (Load::Loaded(columns), _) => columns,
                (_, Load::Loaded(details)) => Arc::new(details.columns.clone()),
                (Load::Loading, _) | (_, Load::Loading) => {
                    self.wait(Loading::Columns(vec![shown]));
                    continue;
                }
                (Load::Failed(error), _) => {
                    self.fail(Failure::Columns(shown), error);
                    continue;
                }
                (Load::NotLoaded, _) => {
                    self.ask(
                        Ask::Columns(namespace, relation),
                        Loading::Columns(vec![shown]),
                    );
                    continue;
                }
            };
            for column in columns.iter() {
                let kind = if column.primary_key {
                    ItemKind::KeyColumn
                } else {
                    ItemKind::Column
                };
                let detail = column_detail(&relation, column);
                items.push(self.item(&column.name, kind, &column.type_name, detail));
            }
        }
        items
    }

    fn namespace_item(&self, name: &str) -> Item {
        let what = namespace_word(self.kind);
        self.item(name, ItemKind::Namespace, &what, format!("{name} · {what}"))
    }

    fn item(&self, name: &str, kind: ItemKind, note: &str, detail: String) -> Item {
        name_item(name, kind, note, detail, self.kind)
    }
}

/// A name of the database, quoted where `db` needs it, and then said why.
fn name_item(name: &str, kind: ItemKind, note: &str, detail: String, db: DbKind) -> Item {
    let insert = qd_sql::quote_identifier(name, db).into_owned();
    if insert == name {
        return Item {
            label: name.to_owned(),
            insert,
            kind,
            note: note.to_owned(),
            detail,
        };
    }
    let detail = format!(
        "{}. {}",
        detail.trim_end_matches('.'),
        quote_reason(name, db)
    );
    Item {
        label: name.to_owned(),
        note: t!("suggest.inserts", note = note, text = insert).into_owned(),
        insert,
        kind,
        detail,
    }
}

fn spelled<'a>(mut names: impl Iterator<Item = &'a String>, name: &str) -> Option<String> {
    let names: Vec<&String> = names.by_ref().collect();
    names
        .iter()
        .find(|candidate| candidate.as_str() == name)
        .or_else(|| {
            names
                .iter()
                .find(|candidate| candidate.eq_ignore_ascii_case(name))
        })
        .map(|found| (*found).clone())
}

/// The relation `qualifier.` stands for: an alias first, then a name.
fn target(qualifier: &str, relations: &[RelationRef]) -> RelationRef {
    let alias = relations.iter().find(|relation| {
        relation
            .alias
            .as_deref()
            .is_some_and(|alias| alias.eq_ignore_ascii_case(qualifier))
    });
    let named = || {
        relations
            .iter()
            .find(|relation| relation.name.eq_ignore_ascii_case(qualifier))
    };
    alias
        .or_else(named)
        .cloned()
        .unwrap_or_else(|| RelationRef {
            namespace: None,
            name: qualifier.to_owned(),
            alias: None,
        })
}

fn column_detail(relation: &str, column: &ColumnInfo) -> String {
    let mut detail = format!("{relation}.{}", column.name);
    if !column.nullable {
        detail.push_str(&format!(" · {}", t!("suggest.not_null")));
    }
    if let Some(default) = &column.default {
        detail.push_str(&format!(" · {}", t!("suggest.default", value = default)));
    }
    if let Some(comment) = &column.comment {
        detail.push_str(&format!(" · {comment}"));
    }
    detail
}

fn relation_word(kind: RelationKind) -> String {
    match kind {
        RelationKind::Table => t!("suggest.table"),
        RelationKind::View => t!("suggest.view"),
        RelationKind::MaterializedView => t!("suggest.materialized_view"),
        RelationKind::ForeignTable => t!("suggest.foreign_table"),
    }
    .into_owned()
}

fn namespace_word(kind: DbKind) -> String {
    match kind.capabilities().namespace {
        NamespaceKind::Schema => t!("suggest.schema").into_owned(),
        NamespaceKind::Database => t!("suggest.database").into_owned(),
    }
}

/// Why the inserted text differs from the name (a name that needs quotes).
fn quote_reason(name: &str, kind: DbKind) -> String {
    match qd_sql::quote_reason(name, kind) {
        QuoteReason::Keyword => t!("suggest.quoted_keyword", word = name.to_uppercase()),
        QuoteReason::Capitals => t!("suggest.quoted_capitals"),
        QuoteReason::Characters => t!("suggest.quoted_characters"),
    }
    .into_owned()
}

/// The line under the list, and whether it is an error.
pub fn status_text(status: &Status, name: &str, product: Option<&str>) -> Option<(String, bool)> {
    let lock = product;
    let reason = |error: &Error| {
        let text = tree::error_text(error, lock);
        match error {
            Error::TimedOut { .. } => lower_first(&text),
            _ => text,
        }
    };
    let text = match status {
        Status::Ready => return None,
        Status::KeysAfterRead => (t!("suggest.keys_after_read").into_owned(), false),
        Status::KeysAfterDocuments => (t!("suggest.keys_after_documents").into_owned(), false),
        Status::NotConnected => (
            t!(
                "suggest.keywords_only",
                name = name,
                keys = crate::shortcuts::label("cmd-i")
            )
            .into_owned(),
            false,
        ),
        Status::Connecting => (t!("suggest.connecting", name = name).into_owned(), false),
        Status::ConnectFailed(reason) => (
            t!("suggest.connect_failed", name = name, reason = reason).into_owned(),
            true,
        ),
        Status::Loading(Loading::Namespaces) => (t!("suggest.loading_names").into_owned(), false),
        Status::Loading(Loading::Tables(of)) => {
            (t!("suggest.loading_tables", of = of).into_owned(), false)
        }
        Status::Loading(Loading::Columns(of)) => (
            t!("suggest.loading_columns", of = of.join(", ")).into_owned(),
            false,
        ),
        Status::Failed(Failure::Namespaces, error) => (
            t!("suggest.failed_names", reason = reason(error)).into_owned(),
            true,
        ),
        Status::Failed(Failure::Tables(of), error) => (
            t!("suggest.failed_tables", of = of, reason = reason(error)).into_owned(),
            true,
        ),
        Status::Failed(Failure::Columns(of), error) => (
            t!("suggest.failed_columns", of = of, reason = reason(error)).into_owned(),
            true,
        ),
    };
    Some(text)
}

fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub struct Menu {
    pub replace: Range<usize>,
    pub typed: String,
    pub items: Vec<Item>,
    pub status: Status,
    pub selected: usize,
    /// See [`Found::keyword_place`].
    pub keyword_place: bool,
    /// The user moved the selection with the arrow keys since the word last changed.
    pub chosen: bool,
}

impl Menu {
    pub fn selected_item(&self) -> Option<&Item> {
        self.items.get(self.selected)
    }
}

/// The keys known of the collection the field filters, and whether any point of it was read.
pub type FilterKeys = Rc<dyn Fn(&App) -> (Vec<FilterKey>, bool)>;

/// None until the database of the tab's connection is known.
pub type DocumentKeysNow = Rc<dyn Fn(&App) -> Option<DocumentKeys>>;

/// Names, each with its note, for a field that holds one of them and nothing else.
pub type NamesNow = Rc<dyn Fn(&App) -> Vec<(String, String)>>;

/// What stands before the text of a field of a canvas. The table is never read: it only makes
/// what follows a condition.
const CANVAS_PREFIX: &str = "select * from t where ";

/// What an editor is suggested, and from where.
enum Source {
    Sql {
        kind: DbKind,
        connection: Option<ConnectionId>,
        /// What stands before the editor's text in the statement: `select * from t where ` for
        /// the WHERE field of Data, so the field is suggested the table's columns.
        prefix: String,
        /// A chosen name or keyword is followed by a space.
        space: bool,
        boxes: Option<Arc<Vec<CanvasBox>>>,
    },
    Filter(FilterKeys),
    Documents(DocumentKeysNow),
    Names(NamesNow),
}

/// What a chosen item does to the editor's text.
struct Insert {
    replace: Range<usize>,
    text: String,
    /// What is selected then, from the start of `replace`: nothing for the caret alone.
    select: Range<usize>,
    /// What goes on from there is suggested where the caret lands: the payload keys, the columns
    /// of a box, the keys a stage takes.
    more: bool,
}

/// The suggestions of one editor.
pub struct Suggest {
    editor: Entity<EditorState>,
    source: Source,
    menu: Option<Menu>,
    /// Opened with Cmd+I: keywords too, wherever the cursor is.
    explicit: bool,
    asked: HashSet<Ask>,
    version: u64,
    /// Where the cursor lands after an insert, whose own change event opens nothing.
    skip_at: Option<usize>,
    /// The last edit put in more than one character (a paste, History's Insert at Cursor): the menu
    /// opens on typing only.
    put_in: bool,
    /// The text length and cursor of the last look, to tell a move from an edit.
    looked: Option<(usize, usize)>,
    connecting: bool,
    connect_failed: Option<SharedString>,
    scroll: UniformListScrollHandle,
    /// Where the menu was last drawn.
    area: Rc<Cell<Bounds<Pixels>>>,
    _looking: Option<Task<()>>,
    _connecting: Option<Task<()>>,
    _reads: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Suggest {
    pub fn new(
        editor: Entity<EditorState>,
        kind: DbKind,
        connection: Option<ConnectionId>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with(
            editor,
            Source::Sql {
                kind,
                connection,
                prefix: String::new(),
                space: false,
                boxes: None,
            },
            cx,
        )
    }

    /// The suggestions of a field of a canvas that takes SQL: a condition with `space`, or an
    /// expression.
    pub fn of_canvas(
        editor: Entity<EditorState>,
        kind: DbKind,
        names: CanvasNames,
        space: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with(
            editor,
            Source::Sql {
                kind,
                connection: names.connection,
                prefix: CANVAS_PREFIX.to_owned(),
                space,
                boxes: Some(Arc::new(names.boxes)),
            },
            cx,
        )
    }

    /// The suggestions of the FILTER field of a collection.
    pub fn of_filter(
        editor: Entity<EditorState>,
        keys: FilterKeys,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with(editor, Source::Filter(keys), cx)
    }

    /// The suggestions of a text about documents: the FILTER field, the stages of Pipeline.
    pub fn of_documents(
        editor: Entity<EditorState>,
        keys: DocumentKeysNow,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with(editor, Source::Documents(keys), cx)
    }

    /// The suggestions of a field that holds one name.
    pub fn of_names(editor: Entity<EditorState>, names: NamesNow, cx: &mut Context<Self>) -> Self {
        Self::with(editor, Source::Names(names), cx)
    }

    fn with(editor: Entity<EditorState>, source: Source, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.subscribe(&editor, |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => this.changed(cx),
                InputEvent::Blur => this.close(cx),
                _ => {}
            }),
            // Emitted just before the `Change` of the same edit.
            cx.subscribe(&editor, |this, _, event: &InputEditsEvent, _| {
                this.put_in = event.edits().iter().any(|(edit, text)| {
                    let end = edit.new_end_byte.min(text.len());
                    let start = edit.start_byte.min(end);
                    let put = text.slice(start..end);
                    // A quote typed comes with the one that closes it.
                    put.chars().nth(1).is_some() && put != "\"\"" && put != "''"
                });
            }),
            cx.observe(&editor, |this, _, cx| this.moved(cx)),
        ];
        Self {
            editor,
            source,
            menu: None,
            explicit: false,
            asked: HashSet::new(),
            version: 0,
            skip_at: None,
            put_in: false,
            looked: None,
            connecting: false,
            connect_failed: None,
            scroll: UniformListScrollHandle::new(),
            area: Rc::default(),
            _looking: None,
            _connecting: None,
            _reads: Vec::new(),
            _subscriptions: subscriptions,
        }
    }

    pub fn menu(&self) -> Option<&Menu> {
        self.menu.as_ref()
    }

    pub fn is_open(&self) -> bool {
        self.menu.is_some()
    }

    pub fn scroll(&self) -> &UniformListScrollHandle {
        &self.scroll
    }

    pub fn set_target(
        &mut self,
        new_kind: DbKind,
        new_connection: Option<ConnectionId>,
        cx: &mut Context<Self>,
    ) {
        let Source::Sql {
            kind, connection, ..
        } = &mut self.source
        else {
            return;
        };
        if *kind != new_kind || *connection != new_connection {
            *kind = new_kind;
            *connection = new_connection;
            self.connect_failed = None;
            self.close(cx);
        }
    }

    pub fn set_prefix(&mut self, text: String) {
        if let Source::Sql { prefix, .. } = &mut self.source {
            *prefix = text;
        }
    }

    /// A chosen name or keyword is followed by a space: WHERE of Data.
    pub fn set_space(&mut self) {
        if let Source::Sql { space, .. } = &mut self.source {
            *space = true;
        }
    }

    pub fn set_boxes(&mut self, now: Vec<CanvasBox>) {
        if let Source::Sql { boxes, .. } = &mut self.source
            && boxes.as_deref() != Some(&now)
        {
            *boxes = Some(Arc::new(now));
        }
    }

    /// Whether `at` is on the menu: a press there is not outside the box its field is in.
    pub fn covers(&self, at: Point<Pixels>) -> bool {
        self.menu.is_some() && self.area.get().contains(&at)
    }

    fn prefix(&self) -> &str {
        match &self.source {
            Source::Sql { prefix, .. } => prefix,
            Source::Filter(_) | Source::Documents(_) | Source::Names(_) => "",
        }
    }

    /// The statement the editor's text is in, and the cursor in it.
    fn statement(&self, cx: &App) -> (Rope, usize) {
        let editor = self.editor.read(cx);
        let prefix = self.prefix();
        if prefix.is_empty() {
            return (editor.text().clone(), editor.cursor());
        }
        let text = format!("{prefix}{}", editor.value());
        (Rope::from_str(&text), prefix.len() + editor.cursor())
    }

    /// `range` of the statement as bytes of the editor's text.
    fn in_editor(&self, range: Range<usize>) -> Range<usize> {
        let at = self.prefix().len();
        range.start.saturating_sub(at)..range.end.saturating_sub(at)
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.version += 1;
        self.explicit = false;
        self.looked = None;
        self._looking = None;
        self.asked.clear();
        crate::suggest_log::closed();
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    pub fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.menu else {
            return;
        };
        if menu.items.is_empty() {
            return;
        }
        let last = menu.items.len() - 1;
        menu.selected = menu.selected.saturating_add_signed(by).min(last);
        menu.chosen = true;
        self.scroll
            .scroll_to_item(menu.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    pub fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(menu) = &mut self.menu
            && ix < menu.items.len()
        {
            menu.selected = ix;
            cx.notify();
        }
    }

    /// Cmd+I: keywords anywhere, and a connection for names when there is none yet. The keychain
    /// may be read here, on the user's key.
    pub fn open(&mut self, saved: Option<SavedConnection>, cx: &mut Context<Self>) {
        self.explicit = true;
        crate::suggest_log::edited();
        if let Some(saved) = saved
            && !self.connecting
        {
            let metadata = Catalogs::of(&saved, cx);
            if !metadata.is_connected() {
                self.connecting = true;
                self.connect_failed = None;
                let connecting = connect::connect_metadata(saved, metadata, cx);
                self._connecting = Some(cx.spawn(async move |this, cx| {
                    let result = connecting.await;
                    let _ = this.update(cx, |this, cx| {
                        this.connecting = false;
                        this.connect_failed = result.err().map(|failure| failure.reason);
                        if this.menu.is_some() || this.explicit {
                            this.look(cx);
                        }
                    });
                }));
            }
        }
        self.look(cx);
    }

    /// Enter: as [`Suggest::accept`], except in a menu that opened by itself where a keyword goes
    /// and whose selection was not moved. That menu closes and gives `false`, so Enter makes its
    /// new line, or runs a field of Data.
    pub fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let unchosen = self
            .menu
            .as_ref()
            .is_some_and(|menu| menu.keyword_place && !menu.chosen);
        if unchosen && !self.explicit {
            self.close(cx);
            return false;
        }
        self.accept(window, cx)
    }

    /// Tab, a click, or Enter where it takes: the selected item replaces the word at the cursor.
    pub fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(item) = self
            .menu
            .as_ref()
            .and_then(|menu| menu.selected_item().cloned())
        else {
            return false;
        };
        self.close(cx);
        let (text, cursor) = self.statement(cx);
        let text = text.to_string();
        let insert = match &self.source {
            Source::Sql { kind, space, .. } => {
                let replace = qd_sql::completion_context(&text, cursor, *kind).replace;
                let on_box = item.kind == ItemKind::CanvasBox;
                let space = *space && item.kind != ItemKind::Namespace && !on_box;
                let after = space.then(|| text[replace.end..].chars().next());
                let (add, over) = match after {
                    Some(None | Some('\n')) => (" ", 0),
                    Some(Some(' ')) => ("", 1),
                    _ => ("", 0),
                };
                let text = format!("{}{add}", item.insert);
                let caret = text.len() + over;
                Insert {
                    select: caret..caret,
                    more: on_box && text.ends_with('.'),
                    text,
                    replace: self.in_editor(replace),
                }
            }
            Source::Filter(_) => {
                let Some(insert) = insert_in_filter(&text, cursor, &item) else {
                    return false;
                };
                insert
            }
            Source::Documents(keys) => {
                let insert =
                    keys(cx).and_then(|known| insert_in_documents(&text, cursor, known, &item));
                let Some(insert) = insert else {
                    return false;
                };
                insert
            }
            Source::Names(_) => Insert {
                replace: 0..text.len(),
                select: item.insert.len()..item.insert.len(),
                text: item.insert,
                more: false,
            },
        };
        let start = insert.replace.start;
        let select = start + insert.select.start..start + insert.select.end;
        let caret = select.end;
        let editor = self.editor.clone();
        editor.update(cx, |editor, cx| {
            editor.set_selected_range(insert.replace, cx);
            editor.replace(insert.text, window, cx);
            if editor.cursor() != caret || !select.is_empty() {
                editor.set_selected_range(select, cx);
            }
        });
        self.skip_at = Some(caret);
        if insert.more {
            self.look(cx);
        }
        true
    }

    fn metadata(&self, cx: &App) -> Option<Metadata> {
        match &self.source {
            Source::Sql { connection, .. } => connection.and_then(|id| Catalogs::get(id, cx)),
            Source::Filter(_) | Source::Documents(_) | Source::Names(_) => None,
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let cursor = editor.cursor();
        let put_in = std::mem::take(&mut self.put_in);
        if self.skip_at.take() == Some(cursor) {
            return;
        }
        if put_in {
            self.close(cx);
            return;
        }
        if !editor.selected_range().is_empty() {
            self.close(cx);
            return;
        }
        let text = editor.text();
        let before = char_before(text, cursor);
        // In a filter the quote opens the menu, and a quoted key may hold any character.
        let json = !matches!(self.source, Source::Sql { .. });
        let word = before.is_some_and(|c| {
            c.is_alphanumeric()
                || matches!(c, '_' | '$' | '.')
                || match self.source {
                    Source::Sql { .. } => false,
                    Source::Filter(_) => c == '"',
                    Source::Documents(_) => matches!(c, '"' | '\''),
                    // A name may hold any character.
                    Source::Names(_) => true,
                }
        });
        if self.menu.is_some() || self.explicit {
            if !json
                && before.is_none_or(|c| c.is_whitespace() || matches!(c, ',' | '(' | ')' | ';'))
            {
                self.close(cx);
                return;
            }
        } else if !word {
            return;
        }
        // Before the look ends: Enter right after a letter must not take an older choice.
        if let Some(menu) = &mut self.menu {
            menu.chosen = false;
        }
        crate::suggest_log::edited();
        self.look(cx);
    }

    /// The cursor moved without an edit: the menu was for another place.
    fn moved(&mut self, cx: &mut Context<Self>) {
        let Some((length, cursor)) = self.looked else {
            return;
        };
        let editor = self.editor.read(cx);
        if editor.text().len() == length && editor.cursor() != cursor {
            self.close(cx);
        }
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        self.version += 1;
        let version = self.version;
        let editor = self.editor.read(cx);
        self.looked = Some((editor.text().len(), editor.cursor()));
        let (kind, boxes) = match &self.source {
            Source::Sql { kind, boxes, .. } => (*kind, boxes.clone()),
            Source::Filter(keys) => {
                let started = Instant::now();
                let found = find_in_filter(&editor.value(), editor.cursor(), || (keys.clone())(cx));
                self.show(found, started.elapsed(), None, None, cx);
                return;
            }
            Source::Documents(keys) => {
                let started = Instant::now();
                let (text, cursor) = (editor.value(), editor.cursor());
                let found = keys(cx).and_then(|known| find_in_documents(&text, cursor, known));
                self.show(found, started.elapsed(), None, None, cx);
                return;
            }
            Source::Names(names) => {
                let started = Instant::now();
                let found = find_name(&editor.value(), names(cx));
                self.show(Some(found), started.elapsed(), None, None, cx);
                return;
            }
        };
        let (text, cursor) = self.statement(cx);
        let metadata = self.metadata(cx);
        let query = Query {
            text,
            cursor,
            kind,
            product: metadata
                .as_ref()
                .and_then(Metadata::server)
                .map(|server| server.product),
            catalog: metadata.as_ref().map(Metadata::snapshot),
            connected: metadata.as_ref().is_some_and(Metadata::is_connected),
            connecting: self.connecting,
            asked: self.asked.clone(),
            boxes,
        };
        let connect_failed = self.connect_failed.clone();
        self._looking = Some(cx.spawn(async move |this, cx| {
            let (found, took) = cx
                .background_executor()
                .spawn(async move {
                    let started = Instant::now();
                    let found = find(&query);
                    (found, started.elapsed())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.version == version {
                    this.show(found, took, connect_failed, metadata, cx);
                }
            });
        }));
    }

    fn show(
        &mut self,
        found: Option<Found>,
        took: Duration,
        connect_failed: Option<SharedString>,
        metadata: Option<Metadata>,
        cx: &mut Context<Self>,
    ) {
        let Some(mut found) = found else {
            self.close(cx);
            return;
        };
        if (!found.auto || found.complete) && !self.explicit {
            self.close(cx);
            return;
        }
        if let (Some(reason), Status::NotConnected) = (connect_failed, &found.status) {
            found.status = Status::ConnectFailed(reason);
        }
        if found.items.is_empty() && matches!(found.status, Status::Ready) {
            self.close(cx);
            return;
        }
        if let Some(metadata) = metadata {
            self.read(found.wants.clone(), metadata, cx);
        }
        // Only a choice the user made: names that arrive late go above the first keyword.
        let kept = self
            .menu
            .as_ref()
            .filter(|menu| menu.selected != 0 && menu.typed == found.typed)
            .and_then(|menu| {
                menu.selected_item()
                    .map(|item| (item.label.clone(), item.kind))
            });
        let selected = kept
            .and_then(|(label, kind)| {
                found
                    .items
                    .iter()
                    .position(|item| item.label == label && item.kind == kind)
            })
            .unwrap_or(0);
        let opened = self.menu.is_none();
        let chosen = self
            .menu
            .as_ref()
            .is_some_and(|menu| menu.chosen && menu.typed == found.typed);
        let replace = self.in_editor(found.replace);
        let menu = self.menu.insert(Menu {
            replace,
            typed: found.typed,
            items: found.items,
            status: found.status,
            selected,
            keyword_place: found.keyword_place,
            chosen,
        });
        if opened || selected == 0 {
            self.scroll.scroll_to_item(selected, ScrollStrategy::Top);
        }
        crate::suggest_log::built(crate::suggest_log::Built {
            find: took,
            items: menu.items.len(),
            loading: matches!(menu.status, Status::Loading(_)),
        });
        cx.notify();
    }

    fn read(&mut self, wants: Vec<Want>, metadata: Metadata, cx: &mut Context<Self>) {
        for want in wants {
            match &want {
                Want::Namespaces => {
                    self.asked.insert(Ask::Namespaces);
                }
                Want::Relations(namespace) => {
                    self.asked.insert(Ask::Relations(namespace.clone()));
                }
                Want::Columns(namespace, relations) => {
                    for relation in relations {
                        self.asked
                            .insert(Ask::Columns(namespace.clone(), relation.clone()));
                    }
                }
            }
            let metadata = metadata.clone();
            let reading = cx.global::<EngineBridge>().spawn(async move {
                match want {
                    Want::Namespaces => metadata.namespaces().await.map(drop),
                    Want::Relations(namespace) => metadata.relations(&namespace).await.map(drop),
                    Want::Columns(namespace, relations) => {
                        let relations: Vec<&str> = relations.iter().map(String::as_str).collect();
                        metadata.columns(&namespace, &relations).await.map(drop)
                    }
                }
            });
            self._reads.retain(|task| !task.is_ready());
            self._reads.push(cx.spawn(async move |this, cx| {
                let _ = reading.await;
                let _ = this.update(cx, |this, cx| {
                    if this.menu.is_some() {
                        this.look(cx);
                    }
                });
            }));
        }
    }
}

/// A word goes in with what follows it, unless it has its value already; a key goes in as JSON
/// writes the server's name of it.
fn insert_in_filter(text: &str, cursor: usize, item: &Item) -> Option<Insert> {
    let at = json_suggest::at(text, cursor)?;
    let mut text = serde_json::to_string(&item.insert).ok()?;
    let mut back = 0;
    let mut more = false;
    if item.kind == ItemKind::Keyword && !at.colon {
        let shape = json_suggest::shape(&item.insert);
        text.push_str(shape.text);
        (back, more) = (shape.back, shape.keys);
    }
    let caret = text.len() - back;
    Some(Insert {
        replace: at.whole,
        select: caret..caret,
        text,
        more,
    })
}

/// The keys of the menu on `field`, of a box that is a view of its own: while the menu is open
/// they are its, not the editor's. Attach it before what else the box does with those keys.
pub fn keys<E: InteractiveElement>(field: E, suggest: &Entity<Suggest>) -> E {
    fn on<A: Action>(
        suggest: &Entity<Suggest>,
        act: impl Fn(&mut Suggest, &A, &mut Window, &mut Context<Suggest>) -> bool + 'static,
    ) -> impl Fn(&A, &mut Window, &mut App) + 'static {
        let suggest = suggest.clone();
        move |action, window, cx| {
            let used = suggest.update(cx, |suggest, cx| {
                suggest.is_open() && act(suggest, action, window, cx)
            });
            if used {
                cx.stop_propagation();
            }
        }
    }
    let step = |suggest: &mut Suggest, by: isize, cx: &mut Context<Suggest>| {
        suggest.step(by, cx);
        true
    };
    field
        .capture_action(on(suggest, move |this, _: &MoveUp, _, cx| {
            step(this, -1, cx)
        }))
        .capture_action(on(suggest, move |this, _: &MoveDown, _, cx| {
            step(this, 1, cx)
        }))
        .capture_action(on(suggest, move |this, _: &MovePageUp, _, cx| {
            step(this, -PAGE, cx)
        }))
        .capture_action(on(suggest, move |this, _: &MovePageDown, _, cx| {
            step(this, PAGE, cx)
        }))
        .capture_action(on(suggest, |this, enter: &Enter, window, cx| {
            !enter.secondary && !enter.shift && this.enter(window, cx)
        }))
        .capture_action(on(suggest, |this, _: &IndentInline, window, cx| {
            this.accept(window, cx)
        }))
        .capture_action(on(suggest, |this, _: &Escape, _, cx| {
            this.close(cx);
            true
        }))
        .on_action({
            let suggest = suggest.clone();
            move |_: &ShowSuggestions, _, cx| suggest.update(cx, |this, cx| this.open(None, cx))
        })
}

const ROWS_SHOWN: usize = 8;
const MENU_WIDTH: f32 = 400.;

/// The menu of suggestions, under the word being typed. `name` and `product` are the tab's
/// connection, for the line under the list.
pub fn menu(
    suggest: &Entity<Suggest>,
    name: &str,
    product: Option<&str>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    use gpui_kit::assets::IconName;
    use gpui_kit::component::{ActiveTheme as _, Icon, h_flex, v_flex};
    use gpui_kit::prelude::FluentBuilder as _;

    use crate::theme::{TEXT_SM, color, tokens};

    let this = suggest.read(cx);
    let menu = this.menu.as_ref()?;
    let editor = this.editor.read(cx);
    let at = menu.replace.start;
    let word = editor.range_to_bounds(&(at..at))?;
    crate::suggest_log::drawn();
    // The name lines up with the word: padding, icon and gap come before it.
    let line = Bounds::new(
        point(word.origin.x - px(31.), word.origin.y),
        size(px(0.), window.line_height()),
    );
    let tokens = tokens(cx);
    let mono = crate::theme::code_font(cx);
    let ui = cx.theme().font_family.clone();
    // 12.5 on 22 px rows at the default 13.
    let text_size = crate::theme::code_text(cx) - 0.5;
    let row_height = text_size + 9.5;
    let footer = status_text(&menu.status, name, product).or_else(|| {
        menu.selected_item()
            .filter(|item| !item.detail.is_empty())
            .map(|item| (item.detail.clone(), false))
    });
    let items: Arc<Vec<Item>> = Arc::new(menu.items.clone());
    let typed = menu.typed.clone();
    let selected = menu.selected;
    let shown = items.len().min(ROWS_SHOWN);
    let list = {
        let items = items.clone();
        let suggest = suggest.clone();
        let mono = mono.clone();
        let ui = ui.clone();
        uniform_list("suggest-list", items.len(), move |range, _, _| {
            range
                .map(|ix| {
                    let item = &items[ix];
                    let on = ix == selected;
                    let keyword = item.kind == ItemKind::Keyword;
                    let icon = match item.kind {
                        ItemKind::Column => Some(IconName::Columns3),
                        ItemKind::KeyColumn => Some(IconName::KeyRound),
                        ItemKind::Table | ItemKind::CanvasBox => Some(IconName::Table2),
                        ItemKind::View => Some(IconName::Eye),
                        ItemKind::Namespace => Some(IconName::Layers),
                        ItemKind::Stage => Some(IconName::StepForward),
                        ItemKind::Keyword => None,
                    };
                    let label: SharedString = item.label.clone().into();
                    let text = match tree::find(&item.label, &typed) {
                        Some(range) => StyledText::new(label.clone())
                            .with_highlights([(
                                range,
                                HighlightStyle {
                                    font_weight: Some(FontWeight::BOLD),
                                    ..Default::default()
                                },
                            )])
                            .into_any_element(),
                        None => label.clone().into_any_element(),
                    };
                    let suggest = suggest.clone();
                    h_flex()
                        .id(("suggest-row", ix))
                        .h(px(row_height))
                        .w_full()
                        .px(px(10.))
                        .gap(px(8.))
                        .when(on, |this| {
                            this.bg(color(tokens.accent))
                                .text_color(color(tokens.accent_fg))
                        })
                        .when(!on && keyword, |this| this.text_color(color(tokens.fg2)))
                        .when(!keyword, |this| this.font_family(mono.clone()))
                        .test_support()
                        .aria_label(label)
                        .aria_description(item.note.clone())
                        .aria_selected(on)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(move |_, window, cx| {
                            suggest.update(cx, |suggest, cx| {
                                suggest.select(ix, cx);
                                suggest.accept(window, cx);
                            });
                        })
                        .when_some(icon, |this, icon| {
                            this.child(
                                Icon::new(icon)
                                    .size(px(13.))
                                    .flex_none()
                                    .when(!on, |icon| icon.text_color(color(tokens.fg2))),
                            )
                        })
                        .child(div().flex_none().child(text))
                        .child(div().flex_1())
                        .child(
                            div()
                                .min_w_0()
                                .flex_shrink(1000.)
                                .pl(px(12.))
                                .truncate()
                                .font_family(ui.clone())
                                .text_size(px(TEXT_SM))
                                .when(!on, |this| this.text_color(color(tokens.fg2)))
                                .child(item.note.clone()),
                        )
                })
                .collect()
        })
        .track_scroll(&this.scroll)
        .h(px(row_height * shown as f32))
        .w_full()
    };
    let element = v_flex()
        .id("suggest-menu")
        .test_support()
        .occlude()
        .w(px(MENU_WIDTH))
        .pt(px(3.))
        .bg(color(tokens.bg))
        .border_1()
        .border_color(color(tokens.line))
        .text_size(px(text_size))
        .text_color(color(tokens.fg))
        .when(shown > 0, |this| this.child(list))
        .when_some(footer, |this, (text, error)| {
            this.child(
                div()
                    .id("suggest-footer")
                    .test_support()
                    .aria_label(text.clone())
                    .min_h(px(24.))
                    .mt(px(3.))
                    .px(px(10.))
                    .py(px(4.))
                    .border_t_1()
                    .border_color(color(tokens.line))
                    .bg(color(tokens.panel))
                    .text_size(px(TEXT_SM))
                    .line_height(relative(1.45))
                    .text_color(color(if error { tokens.err } else { tokens.fg2 }))
                    .child(text),
            )
        })
        .when(shown == 0, |this| this.pb(px(0.)))
        .child({
            let area = this.area.clone();
            canvas(move |bounds, _, _| area.set(bounds), |_, (), _, _| {})
                .absolute()
                .size_full()
        });
    Some(
        deferred(
            anchored()
                .attach(line, Anchor::BottomLeft)
                .snap_to_window_with_margin(px(8.))
                .child(element),
        )
        .with_priority(1)
        .into_any_element(),
    )
}

fn char_before(text: &Rope, cursor: usize) -> Option<char> {
    let cursor = text.floor_char_boundary(cursor.min(text.len()));
    let before = text.floor_char_boundary(cursor.checked_sub(1)?);
    Some(text.char(before))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use gpui_kit::component::input::Rope;
    use qd_core::{DbKind, Error};
    use qd_sql::RelationRef;

    use super::{
        BoxColumn, CANVAS_PREFIX, CanvasBox, Failure, Found, Item, ItemKind, Query, Status,
        complete, find, find_name, quote_reason, status_text, target,
    };

    fn query(text: &str, kind: DbKind) -> Query {
        Query {
            text: Rope::from_str(text),
            cursor: text.len(),
            kind,
            product: None,
            catalog: None,
            connected: false,
            connecting: false,
            asked: HashSet::new(),
            boxes: None,
        }
    }

    fn on(product: &str, text: &str) -> Query {
        Query {
            product: Some(product.to_owned()),
            ..query(text, DbKind::MySql)
        }
    }

    fn labels(query: &Query) -> Vec<String> {
        find(query)
            .unwrap()
            .items
            .into_iter()
            .map(|item| item.label)
            .collect()
    }

    fn offers(query: &Query, label: &str) -> bool {
        labels(query).iter().any(|offered| offered == label)
    }

    #[test]
    fn a_field_of_one_name_offers_those_that_match_all_of_it() {
        let names = || {
            let names = ["status", "customer.name", "stated at", "total"];
            names
                .map(|name| (name.to_owned(), "string".to_owned()))
                .to_vec()
        };
        let labels = |text: &str| -> Vec<String> {
            let found = find_name(text, names());
            assert_eq!(found.replace, 0..text.len());
            found.items.into_iter().map(|item| item.label).collect()
        };
        assert_eq!(labels("").len(), 4, "`Ctrl+Space` in an empty field");
        assert!(!find_name("", names()).auto, "it does not open by itself");
        assert_eq!(labels("stat"), ["status", "stated at"]);
        // A space is part of a name, not the end of a word.
        assert_eq!(labels("stated a"), ["stated at"]);
        assert_eq!(labels("customer.n"), ["customer.name"]);
        assert!(labels("nothing").is_empty());
        assert!(!find_name("nothing", names()).auto);
        assert!(!find_name("statu", names()).complete);
        assert!(find_name("status", names()).complete);
    }

    #[test]
    fn keywords_take_the_case_typed() {
        let found = find(&query("select * from orders where cu", DbKind::Postgres)).unwrap();
        assert!(found.auto);
        assert!(matches!(found.status, Status::NotConnected));
        let first = &found.items[0];
        assert!(first.label.starts_with("CU"), "{first:?}");
        assert_eq!(first.insert, first.label.to_lowercase());
        let found = find(&query("SEL", DbKind::Postgres)).unwrap();
        assert_eq!(found.items[0].insert, "SELECT");
        let found = find(&query("select * from orders gro", DbKind::Postgres)).unwrap();
        let group_by = found.items.iter().find(|item| item.label == "GROUP BY");
        assert_eq!(group_by.unwrap().insert, "group by");
    }

    #[test]
    fn a_word_typed_where_a_keyword_goes_opens_the_menu() {
        for kind in DbKind::ALL {
            for text in ["s", "sel", "select * from orders o", "select 1 fr"] {
                let found = find(&query(text, kind)).unwrap();
                assert!(found.auto, "{text:?} {kind:?}");
                assert!(!found.items.is_empty(), "{text:?} {kind:?}");
            }
            for text in ["", "select * from orders ", "select 1;\n"] {
                assert!(!find(&query(text, kind)).unwrap().auto, "{text:?} {kind:?}");
            }
        }
    }

    #[test]
    fn statement_phrases_at_the_start_and_clause_phrases_after_a_name() {
        let kind = DbKind::Postgres;
        let start = query("ins", kind);
        assert!(offers(&start, "INSERT INTO"));
        assert!(!offers(&query("gro", kind), "GROUP BY"));
        assert!(offers(&query("select 1;\ndel", kind), "DELETE FROM"));
        let clause = query("select * from orders gro", kind);
        assert!(offers(&clause, "GROUP BY"));
        assert!(offers(&clause, "GROUP"), "single words stay");
        assert!(!offers(
            &query("select * from orders ins", kind),
            "INSERT INTO"
        ));
        assert!(offers(
            &query("select * from orders where not", kind),
            "NOT EXISTS"
        ));
    }

    #[test]
    fn each_database_is_offered_its_own_phrases() {
        let clause = "select * from orders o ";
        assert!(offers(
            &query(&format!("{clause}cro"), DbKind::SqlServer),
            "CROSS APPLY"
        ));
        assert!(!offers(
            &query(&format!("{clause}cro"), DbKind::Postgres),
            "CROSS APPLY"
        ));
        assert!(offers(
            &query(&format!("{clause}fu"), DbKind::Sqlite),
            "FULL JOIN"
        ));
        assert!(!offers(
            &query(&format!("{clause}fu"), DbKind::MySql),
            "FULL JOIN"
        ));
        assert!(offers(
            &query("insert into t values (1) on", DbKind::MySql),
            "ON DUPLICATE KEY UPDATE"
        ));
        assert!(!offers(
            &query("insert into t values (1) on", DbKind::Postgres),
            "ON DUPLICATE KEY UPDATE"
        ));
        assert!(offers(&query("tru", DbKind::SqlServer), "TRUNCATE TABLE"));
        assert!(!offers(&query("tru", DbKind::Sqlite), "TRUNCATE TABLE"));
        assert!(offers(
            &query("ins", DbKind::Sqlite),
            "INSERT OR REPLACE INTO"
        ));
        assert!(!offers(
            &query("ins", DbKind::MySql),
            "INSERT OR REPLACE INTO"
        ));
        assert!(offers(&query("ins", DbKind::MySql), "INSERT IGNORE INTO"));
        assert!(!offers(&query("wi", DbKind::SqlServer), "WITH RECURSIVE"));
    }

    #[test]
    fn mysql_and_mariadb_are_offered_their_own_words() {
        let mariadb_only = "elsi";
        let mysql_only = "select * from t latera";
        assert!(offers(&on("MariaDB", mariadb_only), "ELSIF"));
        assert!(!offers(&on("MySQL", mariadb_only), "ELSIF"));
        assert!(!offers(&query(mariadb_only, DbKind::MySql), "ELSIF"));
        assert!(offers(&on("MySQL", mysql_only), "LATERAL"));
        assert!(!offers(&on("MariaDB", mysql_only), "LATERAL"));
        assert!(!offers(&query(mysql_only, DbKind::MySql), "LATERAL"));
        for query in [
            on("MySQL", "sel"),
            on("MariaDB", "sel"),
            query("sel", DbKind::MySql),
        ] {
            assert!(offers(&query, "SELECT"));
        }
        assert!(offers(
            &on("MariaDB", "select * from orders where elsi"),
            "ELSIF"
        ));
        assert!(!offers(
            &on("MySQL", "select * from orders where elsi"),
            "ELSIF"
        ));
    }

    #[test]
    fn a_whole_keyword_with_nothing_longer_shuts_the_menu() {
        let kind = DbKind::Postgres;
        let complete_at = |text: &str| find(&query(text, kind)).unwrap().complete;
        assert!(complete_at("select * from orders where"));
        assert!(complete_at("select * from orders WHERE"));
        assert!(complete_at("select 1 from"));
        assert!(complete_at("select * from orders where id = 1 and"));
        assert!(!complete_at("select * from orders wher"));
        assert!(
            !complete_at("select * from orders group"),
            "GROUP BY goes on"
        );
        assert!(
            !complete_at("select * from orders order"),
            "ORDER BY goes on"
        );
        assert!(!complete_at("select"), "SELECT DISTINCT goes on");
        assert!(!complete_at("select * from orders where status is"));
        assert!(!complete_at("select * from orders o"));
        assert!(!complete_at("select * from ord"));
    }

    #[test]
    fn only_a_keyword_typed_whole_counts() {
        let item = |label: &str, kind: ItemKind| Item {
            label: label.to_owned(),
            insert: label.to_owned(),
            kind,
            note: String::new(),
            detail: String::new(),
        };
        let keyword = item("WHERE", ItemKind::Keyword);
        assert!(complete("where", std::slice::from_ref(&keyword)));
        assert!(complete(
            "Where",
            &[keyword.clone(), item("nowhere", ItemKind::Column)]
        ));
        assert!(!complete(
            "where",
            &[keyword.clone(), item("where_x", ItemKind::Column)]
        ));
        assert!(!complete("id", &[item("id", ItemKind::Column)]));
        assert!(!complete("", &[keyword]));
        assert!(!complete("where", &[]));
    }

    fn canvas_box(alias: &str, table: Option<&str>, columns: &[&str]) -> CanvasBox {
        CanvasBox {
            alias: alias.to_owned(),
            table: table.map(str::to_owned),
            columns: columns
                .iter()
                .map(|name| BoxColumn {
                    name: (*name).to_owned(),
                    type_name: "integer".to_owned(),
                    primary_key: *name == "id" && table.is_some(),
                })
                .collect(),
        }
    }

    /// `|` is the cursor in the text of the field.
    fn on_canvas(marked: &str, kind: DbKind) -> Option<Found> {
        let cursor = marked.find('|').expect("a cursor");
        let text = format!("{CANVAS_PREFIX}{}", marked.replacen('|', "", 1));
        let orders = [
            "id",
            "customer_id",
            "total",
            "order",
            "Placed At",
            "date",
            "a.b",
        ];
        find(&Query {
            cursor: CANVAS_PREFIX.len() + cursor,
            boxes: Some(Arc::new(vec![
                canvas_box("o", Some("orders"), &orders),
                canvas_box("c", Some("customers"), &["id", "name", "total"]),
                canvas_box("ot", None, &["spent", "id"]),
            ])),
            ..query(&text, kind)
        })
    }

    fn canvas_labels(marked: &str) -> Vec<String> {
        let items = on_canvas(marked, DbKind::Postgres).unwrap().items;
        items.into_iter().map(|item| item.label).collect()
    }

    fn names(found: &Found) -> Vec<(&str, &str)> {
        let named = found
            .items
            .iter()
            .filter(|item| item.kind != ItemKind::Keyword);
        named
            .map(|item| (item.label.as_str(), item.insert.as_str()))
            .collect()
    }

    #[test]
    fn a_short_name_and_a_dot_give_the_columns_of_its_box_in_order() {
        let orders = [
            "id",
            "customer_id",
            "total",
            "order",
            "Placed At",
            "date",
            "a.b",
        ];
        for marked in ["o.|", "O.|", "o.| > 5", "c.id = o.|", "sum(o.|", "not o.|"] {
            assert_eq!(canvas_labels(marked), orders, "{marked}");
        }
        assert_eq!(canvas_labels("ot.|"), ["spent", "id"], "a subquery's");
        assert_eq!(canvas_labels("o.t|")[..2], ["total", "date"], "best first");
        assert!(canvas_labels("x.|").is_empty(), "no such box");
        let found = on_canvas("o.|", DbKind::Postgres).unwrap();
        assert!(found.auto && matches!(found.status, Status::Ready) && found.wants.is_empty());
        assert_eq!(found.items[0].kind, ItemKind::KeyColumn);
        assert_eq!(found.items[1].detail, "orders.customer_id");
        let found = on_canvas("ot.|", DbKind::Postgres).unwrap();
        assert_eq!(found.items[1].kind, ItemKind::Column);
        assert_eq!(found.items[1].detail, "ot.id");
    }

    #[test]
    fn a_letter_gives_short_names_then_columns_with_theirs_then_keywords() {
        let found = on_canvas("o|", DbKind::Postgres).unwrap();
        assert_eq!(
            names(&found)[..3],
            [("o", "o."), ("ot", "ot."), ("o.order", "o.\"order\"")]
        );
        assert_eq!(found.items[0].note, "orders");
        assert_eq!(found.items[1].note, "subquery");
        assert!(found.items.iter().any(|item| item.label == "OR"));

        // Two boxes and a subquery have an `id`: each is offered, in the order of the canvas.
        assert_eq!(
            names(&on_canvas("id|", DbKind::Postgres).unwrap()),
            [
                ("o.id", "o.id"),
                ("c.id", "c.id"),
                ("ot.id", "ot.id"),
                ("o.customer_id", "o.customer_id")
            ]
        );
    }

    #[test]
    fn names_are_quoted_as_the_database_does_and_short_names_are_not() {
        for (kind, order, placed) in [
            (DbKind::Postgres, "o.\"order\"", "o.\"Placed At\""),
            (DbKind::Sqlite, "o.\"order\"", "o.\"Placed At\""),
            (DbKind::MySql, "o.`order`", "o.`Placed At`"),
            (DbKind::SqlServer, "o.[order]", "o.[Placed At]"),
        ] {
            let insert = |marked: &str| {
                let found = on_canvas(marked, kind).unwrap();
                let item = found
                    .items
                    .into_iter()
                    .find(|item| item.kind != ItemKind::Keyword);
                item.expect("a name")
            };
            assert_eq!(insert("ord|").insert, order, "{kind:?}");
            let item = insert("placed|");
            assert_eq!(item.insert, placed, "{kind:?}");
            assert_eq!(item.note, format!("integer · inserts {placed}"));
            assert!(item.detail.starts_with("orders.Placed At. The name has"));
            let bare = placed.strip_prefix("o.").unwrap();
            assert_eq!(insert("o.pla|").insert, bare, "{kind:?}");
        }
        let found = on_canvas("a.b|", DbKind::Postgres);
        assert!(found.unwrap().items.is_empty(), "`a` is no box");
        let found = on_canvas("o.a|", DbKind::Postgres).unwrap();
        assert!(names(&found).contains(&("a.b", "\"a.b\"")));
    }

    #[test]
    fn before_a_dot_only_a_short_name_goes() {
        let found = on_canvas("o|.total", DbKind::Postgres).unwrap();
        assert_eq!(names(&found), [("o", "o"), ("ot", "ot")]);
        assert_eq!(found.items.len(), 2, "no keywords");
        assert!(canvas_labels("tot|.total").is_empty());
    }

    #[test]
    fn the_from_of_a_function_takes_a_column_and_that_of_a_select_a_table() {
        assert_eq!(canvas_labels("extract(year from o.|")[2], "total");
        assert_eq!(canvas_labels("extract(year from dat|")[0], "o.date");
        assert!(canvas_labels("exists (select 1 from ord|").is_empty());
        assert!(canvas_labels("exists (select 1 from payments p where p.|").is_empty());
        let inner = "exists (select 1 from payments p where p.order_id = o.i|";
        assert_eq!(canvas_labels(inner)[0], "id");
    }

    #[test]
    fn a_column_named_as_a_keyword_keeps_the_menu_open() {
        let complete = |marked: &str| on_canvas(marked, DbKind::Postgres).unwrap().complete;
        assert!(complete("o.total > 5 and|"));
        assert!(complete("o.total between|"));
        assert!(!complete("date|"), "it goes in as `o.date`");
    }

    #[test]
    fn with_nothing_typed_the_names_are_in_the_order_of_the_canvas() {
        let found = on_canvas("|", DbKind::Postgres).unwrap();
        let labels: Vec<&str> = names(&found).into_iter().map(|(label, _)| label).collect();
        assert_eq!(labels[..5], ["o", "c", "ot", "o.id", "o.customer_id"]);
        assert_eq!(labels[labels.len() - 2..], ["ot.spent", "ot.id"]);
        assert_eq!(found.items.last().unwrap().kind, ItemKind::Keyword);
    }

    #[test]
    fn after_a_column_of_the_canvas_only_a_keyword_goes() {
        let found = on_canvas("o.total i|", DbKind::Postgres).unwrap();
        assert!(found.keyword_place && found.auto);
        assert!(names(&found).is_empty());
        for marked in ["'o.|", "o.total -- o.|", "\"o|", "5|"] {
            assert!(on_canvas(marked, DbKind::Postgres).is_none(), "{marked}");
        }
    }

    #[test]
    fn nothing_in_a_string_or_a_comment() {
        assert!(find(&query("select 'abc", DbKind::Sqlite)).is_none());
        assert!(find(&query("select 1 -- fro", DbKind::Sqlite)).is_none());
    }

    #[test]
    fn a_quoted_name_says_why() {
        assert_eq!(
            quote_reason("Order", DbKind::Sqlite),
            "ORDER is a keyword, so the name is quoted."
        );
        assert_eq!(
            quote_reason("CamelCase", DbKind::Postgres),
            "The name has capitals, so it is quoted."
        );
        assert_eq!(
            quote_reason("odd name", DbKind::MySql),
            "The name has characters a bare name cannot have, so it is quoted."
        );
    }

    #[test]
    fn a_qualifier_is_an_alias_then_a_name() {
        let relations = vec![
            RelationRef {
                namespace: None,
                name: "orders".into(),
                alias: Some("o".into()),
            },
            RelationRef {
                namespace: Some("audit".into()),
                name: "events".into(),
                alias: None,
            },
        ];
        assert_eq!(target("O", &relations).name, "orders");
        assert_eq!(
            target("events", &relations).namespace.as_deref(),
            Some("audit")
        );
        assert_eq!(target("x", &relations).name, "x");
    }

    #[test]
    fn a_timeout_reads_as_part_of_the_line() {
        let status = Status::Failed(
            Failure::Columns("audit.events".into()),
            Error::TimedOut {
                after: std::time::Duration::from_secs(30),
            },
        );
        assert_eq!(
            status_text(&status, "pg", None),
            Some((
                "Couldn't read columns of audit.events: timed out after 30 s.".to_owned(),
                true
            ))
        );
    }

    #[test]
    fn what_it_says_of_each_database() {
        let mut said = String::new();
        for kind in DbKind::ALL {
            said.push_str(&format!("{kind:?}: {}\n", super::namespace_word(kind)));
            for name in [
                "Order",
                "order",
                "CamelCase",
                "Odd Name",
                "odd name",
                "1st",
                "Ngày",
            ] {
                said.push_str(&format!("  {name}: {}\n", quote_reason(name, kind)));
            }
        }
        insta::assert_snapshot!(said);
    }
}
