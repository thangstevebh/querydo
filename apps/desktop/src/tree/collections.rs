//! The collections under a connection of a database without SQL: under each, its vectors and its
//! payload indexes, read when it opens. No count of points: the server lists names only.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use qd_core::{CollectionInfo, Error, PayloadIndex, VectorInfo};
use qd_engine::Load;
use qd_store::ConnectionId;
use rust_i18n::t;

use super::{
    Icon, Line, NodeKey, Note, Phase, Row, Source, State, Wait, Want, error_row, find,
    plain_connection_row, wait_row,
};

/// What was read of the collections of one connection.
#[derive(Default)]
pub struct Collections {
    pub names: Load<Vec<String>>,
    pub infos: HashMap<String, Load<CollectionInfo>>,
}

/// The branches under a collection, in the order they show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CollectionPart {
    Vectors,
    Indexes,
}

/// What an open node has none of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nothing {
    Databases,
    Collections,
    Vectors,
    Indexes,
    DocumentIndexes,
}

impl Nothing {
    pub fn text(self) -> Arc<str> {
        match self {
            Self::Databases => t!("tree.no_databases"),
            Self::Collections => t!("tree.no_collections"),
            Self::Vectors => t!("tree.no_vectors"),
            Self::Indexes => t!("tree.no_payload_indexes"),
            Self::DocumentIndexes => t!("tree.no_indexes"),
        }
        .as_ref()
        .into()
    }
}

/// The server has no collection of that name any more.
pub fn is_gone(error: &Error) -> bool {
    matches!(error, Error::Database(error) if error.code.as_deref() == Some("404"))
}

pub(super) fn connection_rows(
    source: &Source,
    open: &HashSet<NodeKey>,
    rows: &mut Vec<Row>,
    wants: &mut Vec<(ConnectionId, Want)>,
) {
    let key = NodeKey::Connection(source.id);
    let is_open = open.contains(&key);
    let names = match source.collections {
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
            wants.push((source.id, Want::Collections));
        }
        State::Failed(text) => rows.push(error_row(&key, 0, text, false)),
        State::Ready(names) if names.is_empty() => {
            rows.push(nothing_row(key, 1, Nothing::Collections))
        }
        State::Ready(names) => {
            for name in names.iter() {
                collection_rows(source, name.as_str().into(), open, rows, wants);
            }
        }
    }
}

fn collection_rows(
    source: &Source,
    name: Arc<str>,
    open: &HashSet<NodeKey>,
    rows: &mut Vec<Row>,
    wants: &mut Vec<(ConnectionId, Want)>,
) {
    let id = source.id;
    let key = NodeKey::Collection(id, name.clone());
    let is_open = open.contains(&key);
    let info = source
        .collections
        .and_then(|read| read.infos.get(&*name))
        .cloned()
        .unwrap_or_default();
    let failed = is_open && matches!(info, Load::Failed(_));
    rows.push(collection_row(id, name.clone(), None, is_open, failed));
    if !is_open {
        return;
    }
    match info {
        Load::NotLoaded | Load::Loading => {
            rows.push(wait_row(&key, 2, Wait::Loading));
            wants.push((id, Want::Collection(name)));
        }
        Load::Failed(error) if is_gone(&error) => rows.push(Row {
            key,
            depth: 1,
            line: Line::Problem(t!("tree.collection_gone", name = name).as_ref().into()),
        }),
        Load::Failed(error) => {
            let text = super::error_text(&error, None);
            rows.push(error_row(&key, 1, text.into(), false))
        }
        Load::Loaded(info) => {
            let part = |part| NodeKey::CollectionPart(id, name.clone(), part);
            let vectors = part(CollectionPart::Vectors);
            let is_open = open.contains(&vectors);
            let count = Note::Count(info.vectors.len());
            rows.push(part_row(
                vectors.clone(),
                CollectionPart::Vectors,
                count,
                is_open,
            ));
            if is_open {
                rows.extend(
                    info.vectors
                        .iter()
                        .map(|vector| vector_row(id, &name, vector, None)),
                );
                if info.vectors.is_empty() {
                    rows.push(nothing_row(vectors, 3, Nothing::Vectors));
                }
            }
            let indexes = part(CollectionPart::Indexes);
            let is_open = open.contains(&indexes);
            let count = Note::Count(info.indexes.len());
            rows.push(part_row(
                indexes.clone(),
                CollectionPart::Indexes,
                count,
                is_open,
            ));
            if is_open {
                rows.extend(
                    info.indexes
                        .iter()
                        .map(|index| index_row(id, &name, index, None)),
                );
                if info.indexes.is_empty() {
                    rows.push(nothing_row(indexes, 3, Nothing::Indexes));
                }
            }
        }
    }
}

/// The collections whose names match `pattern`, and the vectors and indexes of those read.
pub(super) fn matched(source: &Source, pattern: &str) -> Vec<Row> {
    let id = source.id;
    let mut rows = Vec::new();
    let Some((read, names)) = source
        .collections
        .and_then(|read| Some((read, read.names.loaded()?)))
    else {
        return rows;
    };
    for name in names.iter() {
        let found = find(name, pattern);
        let name: Arc<str> = name.as_str().into();
        let mut parts = Vec::new();
        if let Some(info) = read.infos.get(&*name).and_then(Load::loaded) {
            let vectors: Vec<Row> = info
                .vectors
                .iter()
                .filter_map(|vector| {
                    let range = find(vector.name.as_deref()?, pattern)?;
                    Some(vector_row(id, &name, vector, Some(range)))
                })
                .collect();
            let indexes: Vec<Row> = info
                .indexes
                .iter()
                .filter_map(|index| {
                    let range = find(&index.key, pattern)?;
                    Some(index_row(id, &name, index, Some(range)))
                })
                .collect();
            for (part, found) in [
                (CollectionPart::Vectors, vectors),
                (CollectionPart::Indexes, indexes),
            ] {
                if !found.is_empty() {
                    let key = NodeKey::CollectionPart(id, name.clone(), part);
                    parts.push(part_row(key, part, Note::None, true));
                    parts.extend(found);
                }
            }
        }
        if found.is_some() || !parts.is_empty() {
            rows.push(collection_row(id, name, found, !parts.is_empty(), false));
            rows.extend(parts);
        }
    }
    rows
}

pub(super) fn node(icon: Icon, name: Arc<str>, note: Note, open: Option<bool>) -> Line {
    Line::Node {
        icon,
        name,
        matched: None,
        note,
        open,
        failed: false,
        dim: false,
        tip: None,
    }
}

fn collection_row(
    id: ConnectionId,
    name: Arc<str>,
    found: Option<Range<usize>>,
    open: bool,
    broken: bool,
) -> Row {
    let mut line = node(Icon::Table, name.clone(), Note::None, Some(open));
    if let Line::Node {
        matched, failed, ..
    } = &mut line
    {
        *matched = found;
        *failed = broken;
    }
    Row {
        key: NodeKey::Collection(id, name),
        depth: 1,
        line,
    }
}

fn part_row(key: NodeKey, part: CollectionPart, note: Note, open: bool) -> Row {
    let name = match part {
        CollectionPart::Vectors => t!("tree.vectors"),
        CollectionPart::Indexes => t!("tree.payload_indexes"),
    };
    let icon = if open { Icon::FolderOpen } else { Icon::Folder };
    Row {
        key,
        depth: 2,
        line: node(icon, name.as_ref().into(), note, Some(open)),
    }
}

/// `text · 4 · Dot`; a collection's one vector without a name is *default*.
fn vector_row(
    id: ConnectionId,
    collection: &Arc<str>,
    vector: &VectorInfo,
    found: Option<Range<usize>>,
) -> Row {
    let name: Option<Arc<str>> = vector.name.as_deref().map(Into::into);
    let shown = name
        .clone()
        .unwrap_or_else(|| t!("tree.default").as_ref().into());
    let mut line = node(Icon::Vector, shown, Note::Detail(vector_text(vector)), None);
    if let Line::Node { matched, .. } = &mut line {
        *matched = found;
    }
    Row {
        key: NodeKey::Vector(id, collection.clone(), name),
        depth: 3,
        line,
    }
}

/// `128 · Cosine`, `many × 2 · Cosine`, `sparse`.
pub fn vector_text(vector: &VectorInfo) -> Arc<str> {
    if vector.sparse {
        return t!("tree.vector_sparse").as_ref().into();
    }
    let size = vector.size.map(|size| match vector.multi {
        true => t!("tree.vector_many", size = size).into_owned(),
        false => size.to_string(),
    });
    size.into_iter()
        .chain(vector.distance.clone())
        .collect::<Vec<_>>()
        .join(" · ")
        .into()
}

fn index_row(
    id: ConnectionId,
    collection: &Arc<str>,
    index: &PayloadIndex,
    found: Option<Range<usize>>,
) -> Row {
    let key: Arc<str> = index.key.as_str().into();
    let note = Note::Detail(index.kind.name().into());
    let mut line = node(Icon::Index, key.clone(), note, None);
    if let Line::Node { matched, .. } = &mut line {
        *matched = found;
    }
    Row {
        key: NodeKey::PayloadIndex(id, collection.clone(), key),
        depth: 3,
        line,
    }
}

pub(super) fn nothing_row(key: NodeKey, depth: usize, nothing: Nothing) -> Row {
    Row {
        key,
        depth,
        line: Line::Nothing(nothing),
    }
}

#[cfg(test)]
mod tests {
    use qd_core::{Database, DbError, IndexKind};

    use super::super::{Queries, QueryItem, TableOrder, filtered, rows};
    use super::*;

    fn vector(name: Option<&str>, size: Option<u64>, distance: Option<&str>) -> VectorInfo {
        VectorInfo {
            name: name.map(str::to_owned),
            size,
            distance: distance.map(str::to_owned),
            multi: false,
            sparse: false,
        }
    }

    fn info(vectors: Vec<VectorInfo>, indexes: &[(&str, IndexKind)]) -> CollectionInfo {
        CollectionInfo {
            name: String::new(),
            points: Some(7),
            status: None,
            created: None,
            vectors,
            indexes: indexes
                .iter()
                .map(|(key, kind)| PayloadIndex {
                    key: (*key).to_owned(),
                    kind: kind.clone(),
                    points: None,
                })
                .collect(),
            max_limit: None,
            json: String::new(),
        }
    }

    fn listed(names: &[&str]) -> Collections {
        Collections {
            names: Load::Loaded(Arc::new(
                names.iter().map(|&name| name.to_owned()).collect(),
            )),
            infos: HashMap::new(),
        }
    }

    fn refused(code: &str) -> Error {
        Error::Database(DbError {
            code: Some(code.to_owned()),
            message: "Not found: Collection `products` doesn't exist!".to_owned(),
            detail: None,
            hint: None,
            position: None,
        })
    }

    struct Tree {
        id: ConnectionId,
        phase: Phase,
        read: Option<Collections>,
        open: HashSet<NodeKey>,
    }

    impl Tree {
        fn new(read: Option<Collections>) -> Self {
            let id = ConnectionId::new();
            Self {
                id,
                phase: Phase::Open,
                read,
                open: HashSet::from([NodeKey::Connection(id)]),
            }
        }

        fn open_all(mut self, collection: &str) -> Self {
            let name: Arc<str> = collection.into();
            self.open.extend([
                NodeKey::Collection(self.id, name.clone()),
                NodeKey::CollectionPart(self.id, name.clone(), CollectionPart::Vectors),
                NodeKey::CollectionPart(self.id, name, CollectionPart::Indexes),
            ]);
            self
        }

        fn draw(&self, pattern: Option<&str>) -> (Vec<String>, Vec<Want>) {
            let errors = HashMap::new();
            let sources = [Source {
                id: self.id,
                folder: None,
                name: "vectors-dev",
                kind: "Qdrant",
                db: Database::Qdrant,
                phase: &self.phase,
                catalog: None,
                collections: self.read.as_ref(),
                databases: None,
                database: None,
                errors: &errors,
            }];
            let item = QueryItem {
                id: qd_store::QueryId::new(),
                name: "products by day".into(),
                when: "".into(),
                tip: "".into(),
            };
            let queries = Queries {
                lists: HashMap::from([(None, vec![item])]),
                problem: None,
                shown: true,
            };
            let (shown, wants) = match pattern {
                Some(pattern) => (
                    filtered(&sources, &[], pattern, &queries, &self.open).0,
                    Vec::new(),
                ),
                None => rows(&sources, &[], None, &self.open, &queries, TableOrder::Name),
            };
            let text = shown
                .iter()
                .take_while(|row| row.key != NodeKey::NoConnection)
                .map(|row| format!("{} {}", row.depth, line_text(row)))
                .collect();
            (text, wants.into_iter().map(|(_, want)| want).collect())
        }
    }

    fn line_text(row: &Row) -> String {
        match &row.line {
            Line::Node {
                name, note, failed, ..
            } => {
                let note = match note {
                    Note::Detail(text) => format!(" : {text}"),
                    Note::Count(count) => format!(" ({count})"),
                    _ => String::new(),
                };
                let failed = if *failed { "! " } else { "" };
                format!("{failed}{name}{note}")
            }
            Line::Nothing(nothing) => nothing.text().to_string(),
            Line::Error { text, edit } => format!("error, edit {edit}: {text}"),
            Line::Problem(text) => format!("problem: {text}"),
            other => format!("{other:?}"),
        }
    }

    /// A plain vector, one of many rows, a sparse one, no index.
    #[test]
    fn an_open_collection_shows_its_vectors_and_its_indexes() {
        let mut read = listed(&["articles", "products", "support_tickets"]);
        let mut colbert = vector(Some("colbert"), Some(2), Some("Cosine"));
        colbert.multi = true;
        let mut words = vector(Some("words"), None, None);
        words.sparse = true;
        read.infos.insert(
            "articles".to_owned(),
            Load::Loaded(Arc::new(info(
                vec![
                    colbert,
                    vector(Some("image"), Some(3), Some("Euclid")),
                    words,
                ],
                &[],
            ))),
        );
        read.infos.insert(
            "products".to_owned(),
            Load::Loaded(Arc::new(info(
                vec![vector(None, Some(128), Some("Cosine"))],
                &[
                    ("country", IndexKind::Keyword),
                    ("size.w", IndexKind::Other("matrix".to_owned())),
                ],
            ))),
        );
        let tree = Tree::new(Some(read))
            .open_all("articles")
            .open_all("products");
        let (rows, wants) = tree.draw(None);
        assert_eq!(
            rows,
            [
                "0 vectors-dev : Qdrant",
                "1 articles",
                "2 Vectors (3)",
                "3 colbert : many × 2 · Cosine",
                "3 image : 3 · Euclid",
                "3 words : sparse",
                "2 Payload Indexes (0)",
                "3 No payload indexes.",
                "1 products",
                "2 Vectors (1)",
                "3 default : 128 · Cosine",
                "2 Payload Indexes (2)",
                "3 country : keyword",
                "3 size.w : matrix",
                "1 support_tickets",
            ]
        );
        assert_eq!(wants, []);
    }

    #[test]
    fn the_states_of_a_connection() {
        let mut tree = Tree::new(None);
        tree.open.clear();
        assert_eq!(
            tree.draw(None),
            (vec!["0 vectors-dev : Qdrant".to_owned()], vec![])
        );

        let mut tree = Tree::new(None);
        tree.phase = Phase::Closed;
        let waiting = |tree: &Tree| tree.draw(None);
        assert_eq!(
            waiting(&tree),
            (
                vec![
                    "0 vectors-dev : Qdrant".to_owned(),
                    "1 Wait(Loading)".to_owned()
                ],
                vec![Want::Collections]
            )
        );
        tree.phase = Phase::Connecting;
        assert_eq!(waiting(&tree).0[1], "1 Wait(Connecting)");
        tree.phase = Phase::Failed("Could not connect: this server needs an API key.".into());
        assert_eq!(
            waiting(&tree),
            (
                vec![
                    "0 ! vectors-dev : Qdrant".to_owned(),
                    "0 error, edit true: Could not connect: this server needs an API key."
                        .to_owned()
                ],
                vec![]
            )
        );

        assert_eq!(
            Tree::new(Some(listed(&[]))).draw(None),
            (
                vec![
                    "0 vectors-dev : Qdrant".to_owned(),
                    "1 No collections.".to_owned()
                ],
                vec![]
            )
        );
        let failed = Collections {
            names: Load::Failed(refused("500")),
            infos: HashMap::new(),
        };
        assert_eq!(
            Tree::new(Some(failed)).draw(None).0,
            [
                "0 ! vectors-dev : Qdrant",
                "0 error, edit false: Not found: Collection `products` doesn't exist!",
            ]
        );
    }

    #[test]
    fn an_open_collection_is_read_once_it_opens_and_says_when_it_is_gone() {
        let tree = Tree::new(Some(listed(&["articles", "products"]))).open_all("products");
        let (rows, wants) = tree.draw(None);
        assert_eq!(rows[1..], ["1 articles", "1 products", "2 Wait(Loading)"]);
        assert_eq!(wants, [Want::Collection("products".into())]);

        let mut read = listed(&["articles", "products"]);
        read.infos
            .insert("products".to_owned(), Load::Failed(refused("404")));
        let mut tree = Tree::new(Some(read)).open_all("products");
        let (rows, wants) = tree.draw(None);
        assert_eq!(
            rows[1..],
            [
                "1 articles",
                "1 ! products",
                "1 problem: products no longer exists. Refresh the connection to read the list \
                 again.",
            ]
        );
        assert_eq!(
            wants,
            [],
            "a collection that is gone is not asked for again"
        );

        let read = tree.read.as_mut().unwrap();
        read.infos
            .insert("products".to_owned(), Load::Failed(refused("403")));
        assert!(tree.draw(None).0[3].starts_with("1 error, edit false: "));
    }

    #[test]
    fn the_filter_finds_collections_and_what_was_read_of_them() {
        let mut read = listed(&["articles", "products"]);
        read.infos.insert(
            "articles".to_owned(),
            Load::Loaded(Arc::new(info(
                vec![
                    vector(None, Some(4), Some("Dot")),
                    vector(Some("prod_image"), Some(3), Some("Dot")),
                ],
                &[
                    ("product_id", IndexKind::Integer),
                    ("tag", IndexKind::Keyword),
                ],
            ))),
        );
        let tree = Tree::new(Some(read));
        assert_eq!(
            tree.draw(Some("PROD")).0,
            [
                "0 vectors-dev : Qdrant",
                "1 articles",
                "2 Vectors",
                "3 prod_image : 3 · Dot",
                "2 Payload Indexes",
                "3 product_id : integer",
                "1 products",
            ]
        );
        assert_eq!(tree.draw(Some("default")).0, Vec::<String>::new());
        assert_eq!(tree.draw(Some("vectors")).0, ["0 vectors-dev : Qdrant"]);
        assert_eq!(Tree::new(None).draw(Some("prod")).0, Vec::<String>::new());
    }

    #[test]
    fn vectors_say_their_size_and_distance() {
        let mut sizeless = vector(Some("a"), None, Some("Dot"));
        assert_eq!(&*vector_text(&sizeless), "Dot");
        sizeless.distance = None;
        assert_eq!(&*vector_text(&sizeless), "");
    }
}
