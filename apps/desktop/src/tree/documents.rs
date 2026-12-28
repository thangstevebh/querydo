//! The databases under a connection of a document database: under each its collections, and under a
//! collection its indexes, read when it opens. No count of documents: the server would have to be
//! asked about each collection.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use qd_core::{CollectionKind, CollectionName, DocumentCollection, DocumentIndex, KeyOrder};
use qd_engine::Load;
use qd_store::ConnectionId;
use rust_i18n::t;

use super::collections::{node, nothing_row};
use super::{
    Icon, Line, NodeKey, Note, Nothing, Phase, Row, Source, State, Wait, Want, error_row, find,
    plain_connection_row, wait_row,
};

/// What was read of the databases of one connection.
#[derive(Default)]
pub struct Databases {
    pub names: Load<Vec<String>>,
    pub collections: HashMap<String, Load<Vec<DocumentCollection>>>,
    pub indexes: HashMap<CollectionName, Load<Vec<DocumentIndex>>>,
}

impl Databases {
    /// `name` and what is under it is read again.
    pub fn forget(&mut self, name: &str) {
        self.collections.remove(name);
        self.indexes.retain(|key, _| key.database != name);
    }

    /// `name` is not there any more. The others stay as they were read.
    pub fn lose(&mut self, name: &CollectionName) {
        self.indexes.remove(name);
        if let Some(known) = self.collections.get_mut(&name.database)
            && let Some(before) = known.loaded()
        {
            let left = before.iter().filter(|it| it.name != name.collection);
            *known = Load::Loaded(Arc::new(left.cloned().collect()));
        }
    }

    /// In the order the tree shows them: those of the server last. The one the connection opens is
    /// there also when the server has none of that name.
    fn shown<'a>(&'a self, source: &Source<'a>) -> Option<Vec<&'a str>> {
        let names = self.names.loaded()?;
        let mut shown: Vec<&str> = names.iter().map(String::as_str).collect();
        if let Some(default) = source.database
            && !shown.contains(&default)
        {
            shown.push(default);
            shown.sort_unstable();
        }
        shown.sort_by_key(|name| of_the_server(source, name));
        Some(shown)
    }
}

fn of_the_server(source: &Source, name: &str) -> bool {
    source.db.own_databases().contains(&name)
}

pub(super) fn connection_rows(
    source: &Source,
    open: &HashSet<NodeKey>,
    rows: &mut Vec<Row>,
    wants: &mut Vec<(ConnectionId, Want)>,
) {
    let id = source.id;
    let key = NodeKey::Connection(id);
    let is_open = open.contains(&key);
    let names = match source.databases {
        Some(read) => super::state(read.names.clone(), None, source),
        None => State::Waiting,
    };
    let mut row = plain_connection_row(source, None, is_open);
    if let Line::Node { failed, .. } = &mut row.line {
        *failed = matches!(source.phase, Phase::Failed(_)) || matches!(names, State::Failed(_));
    }
    rows.push(row);
    if !is_open {
        return;
    }
    if let Phase::Failed(text) = source.phase {
        rows.push(error_row(&key, 0, text.clone(), true));
        return;
    }
    match names {
        State::Waiting => {
            let wait = match source.phase {
                Phase::Connecting => Wait::Connecting,
                _ => Wait::Loading,
            };
            rows.push(wait_row(&key, 1, wait));
            wants.push((id, Want::Databases));
        }
        State::Failed(text) => rows.push(error_row(&key, 0, text, false)),
        State::Ready(_) => {
            let read = source.databases.expect("their names were read");
            let names = read.shown(source).unwrap_or_default();
            if names.is_empty() {
                rows.push(nothing_row(key, 1, Nothing::Databases));
            }
            for name in names {
                database_rows(source, read, name.into(), open, rows, wants);
            }
        }
    }
}

fn database_rows(
    source: &Source,
    read: &Databases,
    name: Arc<str>,
    open: &HashSet<NodeKey>,
    rows: &mut Vec<Row>,
    wants: &mut Vec<(ConnectionId, Want)>,
) {
    let id = source.id;
    let key = NodeKey::Database(id, name.clone());
    let is_open = open.contains(&key);
    let load = read.collections.get(&*name).cloned().unwrap_or_default();
    let failed = is_open && matches!(load, Load::Failed(_));
    rows.push(database_row(source, name.clone(), None, is_open, failed));
    if !is_open {
        return;
    }
    match super::state(load, None, source) {
        State::Waiting => {
            rows.push(wait_row(&key, 2, Wait::Loading));
            wants.push((id, Want::DocumentCollections(name)));
        }
        State::Failed(text) => rows.push(error_row(&key, 1, text, false)),
        State::Ready(collections) if collections.is_empty() => {
            rows.push(nothing_row(key, 2, Nothing::Collections))
        }
        State::Ready(collections) => {
            for collection in collections.iter() {
                collection_rows(source, read, &name, collection, open, rows, wants);
            }
        }
    }
}

fn collection_rows(
    source: &Source,
    read: &Databases,
    database: &Arc<str>,
    collection: &DocumentCollection,
    open: &HashSet<NodeKey>,
    rows: &mut Vec<Row>,
    wants: &mut Vec<(ConnectionId, Want)>,
) {
    let id = source.id;
    let name: Arc<str> = collection.name.as_str().into();
    let key = NodeKey::Documents(id, database.clone(), name.clone());
    if let CollectionKind::View { .. } = collection.kind {
        rows.push(collection_row(id, database, collection, None, None, false));
        return;
    }
    let is_open = open.contains(&key);
    let load = read
        .indexes
        .get(&CollectionName::new(&**database, &*name))
        .cloned()
        .unwrap_or_default();
    let failed = is_open && matches!(load, Load::Failed(_));
    rows.push(collection_row(
        id,
        database,
        collection,
        None,
        Some(is_open),
        failed,
    ));
    if !is_open {
        return;
    }
    match super::state(load, None, source) {
        State::Waiting => {
            rows.push(wait_row(&key, 3, Wait::Loading));
            wants.push((id, Want::DocumentIndexes(database.clone(), name)));
        }
        State::Failed(text) => rows.push(error_row(&key, 2, text, false)),
        State::Ready(indexes) => {
            let key = NodeKey::DocumentIndexes(id, database.clone(), name.clone());
            let is_open = open.contains(&key);
            let count = Note::Count(indexes.len());
            rows.push(indexes_row(key.clone(), count, is_open));
            if !is_open {
                return;
            }
            if indexes.is_empty() {
                rows.push(nothing_row(key, 4, Nothing::DocumentIndexes));
            }
            rows.extend(
                indexes
                    .iter()
                    .map(|index| index_row(id, database, &name, index, None)),
            );
        }
    }
}

/// The databases, collections and indexes whose names match `pattern` in what was read, with what
/// they are in, and how many databases were not read. Those of the server count only once open.
pub(super) fn matched(source: &Source, pattern: &str) -> (Vec<Row>, usize) {
    let id = source.id;
    let mut rows = Vec::new();
    let mut not_loaded = 0;
    let Some((read, names)) = source
        .databases
        .and_then(|read| Some((read, read.shown(source)?)))
    else {
        return (rows, not_loaded);
    };
    for name in names {
        let found = find(name, pattern);
        let database: Arc<str> = name.into();
        let mut inside = Vec::new();
        match read.collections.get(name).and_then(Load::loaded) {
            None if of_the_server(source, name) => {}
            None => not_loaded += 1,
            Some(collections) => {
                for collection in collections.iter() {
                    inside.extend(matched_collection(id, read, &database, collection, pattern));
                }
            }
        }
        if found.is_some() || !inside.is_empty() {
            let open = !inside.is_empty();
            rows.push(database_row(source, database, found, open, false));
            rows.extend(inside);
        }
    }
    (rows, not_loaded)
}

fn matched_collection(
    id: ConnectionId,
    read: &Databases,
    database: &Arc<str>,
    collection: &DocumentCollection,
    pattern: &str,
) -> Vec<Row> {
    let name: Arc<str> = collection.name.as_str().into();
    let found = find(&name, pattern);
    let place = CollectionName::new(&**database, &*name);
    let indexes: Vec<Row> = read
        .indexes
        .get(&place)
        .and_then(Load::loaded)
        .into_iter()
        .flat_map(|indexes| indexes.iter())
        .filter_map(|index| {
            let range = find(&index.name, pattern)?;
            Some(index_row(id, database, &name, index, Some(range)))
        })
        .collect();
    if found.is_none() && indexes.is_empty() {
        return Vec::new();
    }
    let open = match collection.kind {
        CollectionKind::View { .. } => None,
        _ => Some(!indexes.is_empty()),
    };
    let mut rows = vec![collection_row(id, database, collection, found, open, false)];
    if !indexes.is_empty() {
        let key = NodeKey::DocumentIndexes(id, database.clone(), name);
        rows.push(indexes_row(key, Note::None, true));
        rows.extend(indexes);
    }
    rows
}

fn database_row(
    source: &Source,
    name: Arc<str>,
    found: Option<Range<usize>>,
    open: bool,
    broken: bool,
) -> Row {
    let of_the_server = of_the_server(source, &name);
    let note = if source.database == Some(&*name) {
        Note::Default
    } else if of_the_server {
        Note::Detail(t!("tree.system").as_ref().into())
    } else {
        Note::None
    };
    let mut line = node(Icon::Namespace, name.clone(), note, Some(open));
    if let Line::Node {
        matched,
        failed,
        dim,
        ..
    } = &mut line
    {
        *matched = found;
        *failed = broken;
        *dim = of_the_server;
    }
    Row {
        key: NodeKey::Database(source.id, name),
        depth: 1,
        line,
    }
}

fn collection_row(
    id: ConnectionId,
    database: &Arc<str>,
    collection: &DocumentCollection,
    found: Option<Range<usize>>,
    open: Option<bool>,
    broken: bool,
) -> Row {
    let (icon, note) = match &collection.kind {
        CollectionKind::Collection => (Icon::Table, None),
        CollectionKind::TimeSeries => (Icon::Table, Some(t!("tree.time_series"))),
        CollectionKind::View { on: Some(on) } => (Icon::View, Some(t!("tree.view_on", name = on))),
        CollectionKind::View { on: None } => (Icon::View, Some(t!("tree.view"))),
    };
    let note = note.map_or(Note::None, |note| Note::Detail(note.as_ref().into()));
    let name: Arc<str> = collection.name.as_str().into();
    let mut line = node(icon, name.clone(), note, open);
    if let Line::Node {
        matched, failed, ..
    } = &mut line
    {
        *matched = found;
        *failed = broken;
    }
    Row {
        key: NodeKey::Documents(id, database.clone(), name),
        depth: 2,
        line,
    }
}

fn indexes_row(key: NodeKey, note: Note, open: bool) -> Row {
    let icon = if open { Icon::FolderOpen } else { Icon::Folder };
    Row {
        key,
        depth: 3,
        line: node(icon, t!("tree.indexes").as_ref().into(), note, Some(open)),
    }
}

fn index_row(
    id: ConnectionId,
    database: &Arc<str>,
    collection: &Arc<str>,
    index: &DocumentIndex,
    found: Option<Range<usize>>,
) -> Row {
    let name: Arc<str> = index.name.as_str().into();
    let note = match index_text(index) {
        text if text.is_empty() => Note::None,
        text => Note::Detail(text.into()),
    };
    let mut line = node(Icon::Index, name.clone(), note, None);
    if let Line::Node { matched, .. } = &mut line {
        *matched = found;
    }
    Row {
        key: NodeKey::DocumentIndex(id, database.clone(), collection.clone(), name),
        depth: 4,
        line,
    }
}

/// `unique · TTL`, `text`, `2dsphere`: what sets an index apart, in the words of the server.
pub fn index_text(index: &DocumentIndex) -> String {
    let mut words: Vec<&str> = Vec::new();
    for key in &index.keys {
        if let KeyOrder::Special(kind) = &key.order
            && !words.contains(&kind.as_str())
        {
            words.push(kind);
        }
    }
    words.extend(
        [
            (index.unique, "unique"),
            (index.expires_after_seconds.is_some(), "TTL"),
            (index.partial, "partial"),
            (index.sparse, "sparse"),
            (index.hidden, "hidden"),
        ]
        .into_iter()
        .filter_map(|(is, word)| is.then_some(word)),
    );
    words.join(" · ")
}

#[cfg(test)]
mod tests {
    use qd_core::{Database, DbError, DocumentBytes, Error, IndexKey};

    use super::super::{NotLoaded, Queries, TableOrder, filtered, rows};
    use super::*;

    fn collection(name: &str, kind: CollectionKind) -> DocumentCollection {
        DocumentCollection {
            name: name.to_owned(),
            kind,
            capped: false,
            raw: DocumentBytes(Vec::new()),
        }
    }

    fn index(name: &str, order: KeyOrder) -> DocumentIndex {
        DocumentIndex {
            name: name.to_owned(),
            keys: vec![IndexKey {
                path: "key".to_owned(),
                order,
            }],
            unique: false,
            sparse: false,
            hidden: false,
            partial: false,
            expires_after_seconds: None,
            raw: DocumentBytes(Vec::new()),
        }
    }

    fn loaded<T>(values: Vec<T>) -> Load<Vec<T>> {
        Load::Loaded(Arc::new(values))
    }

    fn refused() -> Error {
        Error::Database(DbError {
            code: Some("Unauthorized".to_owned()),
            message: "not authorized on shop to execute command".to_owned(),
            detail: None,
            hint: None,
            position: None,
        })
    }

    struct Tree {
        id: ConnectionId,
        phase: Phase,
        read: Option<Databases>,
        database: Option<&'static str>,
        open: HashSet<NodeKey>,
    }

    impl Tree {
        fn new(names: &[&str]) -> Self {
            let id = ConnectionId::new();
            Self {
                id,
                phase: Phase::Open,
                read: Some(Databases {
                    names: loaded(names.iter().map(|&name| name.to_owned()).collect()),
                    ..Databases::default()
                }),
                database: None,
                open: HashSet::from([NodeKey::Connection(id)]),
            }
        }

        /// `shop` with each kind of collection, all open.
        fn shop() -> Self {
            let mut tree = Self::new(&["admin", "local", "shop", "zoo"]);
            let read = tree.read.as_mut().unwrap();
            let on = Some("orders".to_owned());
            let collections = vec![
                collection("door_visits", CollectionKind::TimeSeries),
                collection("hidden_view", CollectionKind::View { on: None }),
                collection("orders", CollectionKind::Collection),
                collection("paid_orders", CollectionKind::View { on }),
            ];
            read.collections.insert("shop".into(), loaded(collections));
            let unique = DocumentIndex {
                unique: true,
                ..index("number_1", KeyOrder::Ascending)
            };
            let indexes = vec![index("_id_", KeyOrder::Ascending), unique];
            let orders = CollectionName::new("shop", "orders");
            read.indexes.insert(orders, loaded(indexes));
            let visits = CollectionName::new("shop", "door_visits");
            read.indexes.insert(visits, loaded(Vec::new()));
            for name in ["door_visits", "orders", "paid_orders"] {
                let (shop, name): (Arc<str>, Arc<str>) = ("shop".into(), name.into());
                tree.open.extend([
                    NodeKey::Database(tree.id, shop.clone()),
                    NodeKey::Documents(tree.id, shop.clone(), name.clone()),
                    NodeKey::DocumentIndexes(tree.id, shop, name),
                ]);
            }
            tree
        }

        fn with(&self, pattern: Option<&str>) -> (Vec<Row>, Vec<Want>, NotLoaded) {
            let errors = HashMap::new();
            let sources = [Source {
                id: self.id,
                folder: None,
                name: "shop-dev",
                kind: "MongoDB",
                db: Database::MongoDb,
                phase: &self.phase,
                catalog: None,
                collections: None,
                databases: self.read.as_ref(),
                database: self.database,
                errors: &errors,
            }];
            let queries = Queries::default();
            match pattern {
                Some(pattern) => {
                    let (rows, left) = filtered(&sources, &[], pattern, &queries, &self.open);
                    (rows, Vec::new(), left)
                }
                None => {
                    let order = TableOrder::Name;
                    let (rows, wants) = rows(&sources, &[], None, &self.open, &queries, order);
                    let wants = wants.into_iter().map(|(_, want)| want).collect();
                    (rows, wants, NotLoaded::default())
                }
            }
        }

        fn draw(&self) -> (Vec<String>, Vec<Want>) {
            let (rows, wants, _) = self.with(None);
            (rows.iter().map(line).collect(), wants)
        }

        fn find(&self, pattern: &str) -> (Vec<String>, NotLoaded) {
            let (rows, _, left) = self.with(Some(pattern));
            (rows.iter().map(line).collect(), left)
        }
    }

    fn line(row: &Row) -> String {
        let text = match &row.line {
            Line::Node {
                name,
                note,
                open,
                failed,
                dim,
                ..
            } => {
                let sign = match open {
                    Some(true) => "- ",
                    Some(false) => "+ ",
                    None => "",
                };
                let note = match note {
                    Note::Detail(text) => format!(" : {text}"),
                    Note::Count(count) => format!(" ({count})"),
                    Note::Default => " : default".to_owned(),
                    _ => String::new(),
                };
                let failed = if *failed { "! " } else { "" };
                let dim = if *dim { " dim" } else { "" };
                format!("{sign}{failed}{name}{note}{dim}")
            }
            Line::Wait(wait) => format!("{wait:?}"),
            Line::Nothing(nothing) => nothing.text().to_string(),
            Line::Error { text, edit } => format!("error, edit {edit}: {text}"),
            other => format!("{other:?}"),
        };
        format!("{}{text}", "  ".repeat(row.depth))
    }

    #[test]
    fn every_kind_of_collection_and_index() {
        assert_eq!(
            Tree::shop().draw(),
            (
                vec![
                    "- shop-dev : MongoDB".to_owned(),
                    "  - shop".into(),
                    "    - door_visits : time series".into(),
                    "      - Indexes (0)".into(),
                    "        No indexes.".into(),
                    "    hidden_view : view".into(),
                    "    - orders".into(),
                    "      - Indexes (2)".into(),
                    "        _id_".into(),
                    "        number_1 : unique".into(),
                    "    paid_orders : view on orders".into(),
                    "  + zoo".into(),
                    "  + admin : system dim".into(),
                    "  + local : system dim".into(),
                ],
                Vec::new()
            )
        );
    }

    /// Its row goes before the server is asked again, and nothing else does.
    #[test]
    fn a_collection_that_is_gone_leaves_the_others() {
        let mut tree = Tree::shop();
        let read = tree.read.as_mut().unwrap();
        read.lose(&CollectionName::new("shop", "orders"));
        read.lose(&CollectionName::new("shop", "none"));
        read.lose(&CollectionName::new("zoo", "door_visits"));
        let (rows, wants) = tree.draw();
        assert_eq!(
            rows[1..],
            [
                "  - shop",
                "    - door_visits : time series",
                "      - Indexes (0)",
                "        No indexes.",
                "    hidden_view : view",
                "    paid_orders : view on orders",
                "  + zoo",
                "  + admin : system dim",
                "  + local : system dim",
            ]
        );
        assert_eq!(wants, [], "nothing is read for a row that went");
    }

    #[test]
    fn the_database_of_the_connection_shows_when_the_server_has_none_of_that_name() {
        let mut tree = Tree::new(&["admin", "shop"]);
        tree.database = Some("shopp");
        let shopp = NodeKey::Database(tree.id, "shopp".into());
        tree.open.insert(shopp);
        let (rows, wants) = tree.draw();
        assert_eq!(
            rows,
            [
                "- shop-dev : MongoDB",
                "  + shop",
                "  - shopp : default",
                "    Loading",
                "  + admin : system dim"
            ]
        );
        assert_eq!(wants, [Want::DocumentCollections("shopp".into())]);
        let read = tree.read.as_mut().unwrap();
        read.collections.insert("shopp".into(), loaded(Vec::new()));
        assert_eq!(tree.draw().0[3], "    No collections.");
    }

    /// The server's own can be the one the connection opens.
    #[test]
    fn admin_can_be_the_default() {
        let mut tree = Tree::new(&["admin", "shop"]);
        tree.database = Some("admin");
        assert_eq!(tree.draw().0[1..], ["  + shop", "  + admin : default dim"]);
    }

    #[test]
    fn each_part_is_asked_for_when_its_node_opens() {
        let mut tree = Tree::new(&[]);
        assert_eq!(tree.draw().0[1..], ["  No databases."]);
        tree.read = None;
        assert_eq!(tree.draw().1, [Want::Databases]);
        tree.phase = Phase::Connecting;
        assert_eq!(tree.draw().0[1..], ["  Connecting"]);
        tree.open.clear();
        assert_eq!(tree.draw(), (vec!["+ shop-dev : MongoDB".into()], vec![]));

        let mut tree = Tree::shop();
        tree.read.as_mut().unwrap().indexes.clear();
        assert_eq!(
            tree.draw().1,
            [
                Want::DocumentIndexes("shop".into(), "door_visits".into()),
                Want::DocumentIndexes("shop".into(), "orders".into()),
            ],
            "never of a view"
        );
    }

    #[test]
    fn an_error_shows_where_it_was_read() {
        let mut tree = Tree::shop();
        let orders = CollectionName::new("shop", "orders");
        let read = tree.read.as_mut().unwrap();
        read.indexes.insert(orders, Load::Failed(refused()));
        assert_eq!(
            tree.draw().0[6..8],
            [
                "    - ! orders",
                "    error, edit false: not authorized on shop to execute command"
            ]
        );
        let read = tree.read.as_mut().unwrap();
        read.collections
            .insert("shop".into(), Load::Failed(refused()));
        assert_eq!(
            tree.draw().0[1..3],
            [
                "  - ! shop",
                "  error, edit false: not authorized on shop to execute command"
            ]
        );
        tree.phase = Phase::Failed("Could not connect: refused.".into());
        assert_eq!(
            tree.draw().0,
            [
                "- ! shop-dev : MongoDB",
                "error, edit true: Could not connect: refused."
            ]
        );
    }

    #[test]
    fn the_filter_finds_what_was_read() {
        let tree = Tree::shop();
        let left = NotLoaded {
            databases: 1,
            only_databases: true,
            ..NotLoaded::default()
        };
        assert_eq!(
            tree.find("ORDERS"),
            (
                vec![
                    "- shop-dev : MongoDB".to_owned(),
                    "  - shop".into(),
                    "    + orders".into(),
                    "    paid_orders : view on orders".into(),
                ],
                left
            )
        );
        assert_eq!(
            tree.find("number").0,
            [
                "- shop-dev : MongoDB",
                "  - shop",
                "    - orders",
                "      - Indexes",
                "        number_1 : unique",
            ]
        );
        assert_eq!(
            tree.find("loc").0,
            ["- shop-dev : MongoDB", "  + local : system dim"]
        );
        assert_eq!(tree.find("nothing"), (vec![], left));
        assert_eq!(
            left.text(),
            "Searching loaded databases only. 1 database is not loaded yet."
        );
        let both = NotLoaded {
            schemas: 1,
            databases: 2,
            only_databases: false,
        };
        assert_eq!(
            both.text(),
            "Searching loaded schemas and databases only. 3 are not loaded yet."
        );
        let none = |only_databases| NotLoaded {
            only_databases,
            ..NotLoaded::default()
        };
        assert_eq!(none(true).text(), "Searching loaded databases only.");
        assert_eq!(none(false).text(), "Searching loaded schemas only.");
    }

    #[test]
    fn what_sets_an_index_apart() {
        let plain = index("_id_", KeyOrder::Ascending);
        assert_eq!(index_text(&plain), "");
        let text = index("body_text", KeyOrder::Special("text".to_owned()));
        assert_eq!(index_text(&text), "text");
        let mut many = index("a", KeyOrder::Special("2dsphere".to_owned()));
        many.keys.push(many.keys[0].clone());
        many.unique = true;
        many.expires_after_seconds = Some(0);
        many.partial = true;
        many.sparse = true;
        many.hidden = true;
        assert_eq!(
            index_text(&many),
            "2dsphere · unique · TTL · partial · sparse · hidden"
        );
    }

    #[test]
    fn a_database_and_what_is_under_it_are_forgotten_together() {
        let mut read = Tree::shop().read.unwrap();
        let zoo = CollectionName::new("zoo", "cats");
        read.indexes.insert(zoo.clone(), loaded(Vec::new()));
        read.forget("shop");
        assert!(read.collections.is_empty());
        assert_eq!(read.indexes.keys().collect::<Vec<_>>(), [&zoo]);
        assert!(read.names.loaded().is_some());
    }

    #[test]
    fn keys_know_what_they_are_under() {
        let id = ConnectionId::new();
        let (shop, orders): (Arc<str>, Arc<str>) = ("shop".into(), "orders".into());
        let database = NodeKey::Database(id, shop.clone());
        let documents = NodeKey::Documents(id, shop.clone(), orders.clone());
        let branch = NodeKey::DocumentIndexes(id, shop.clone(), orders.clone());
        let row = NodeKey::DocumentIndex(id, shop.clone(), orders, "_id_".into());
        for key in [&documents, &branch, &row] {
            assert!(key.is_under(&database), "{key:?}");
            assert!(key.is_under(&documents), "{key:?}");
            assert!(key.is_under(&NodeKey::Connection(id)), "{key:?}");
            assert!(!key.is_under(&NodeKey::Connection(ConnectionId::new())));
            assert_eq!(key.refresh(), None);
        }
        assert!(!database.is_under(&documents));
        // Of the same name in another database.
        let other = NodeKey::Documents(id, "zoo".into(), "orders".into());
        assert!(!other.is_under(&documents));
        assert_eq!(branch.owner(), Some(documents.clone()));
        assert_eq!(documents.owner(), Some(documents));
        assert_eq!(row.owner(), None);
    }
}
