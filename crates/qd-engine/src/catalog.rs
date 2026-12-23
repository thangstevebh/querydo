//! The metadata cache of one saved connection: what the schema tree and completion read without
//! waiting. Parts sit behind `Arc`, so a new snapshot after each change copies little.

use std::collections::BTreeMap;
use std::mem::size_of;
use std::sync::Arc;

use qd_core::{
    ColumnInfo, Error, IndexInfo, KeyInfo, KeyKind, MetadataLimit, Namespace, Reference, Relation,
    RelationDetails, RelationProperties, TableSize, TriggerEvent, TriggerInfo,
};

/// One part of the cache.
#[derive(Debug, Default)]
pub enum Load<T> {
    #[default]
    NotLoaded,
    Loading,
    Loaded(Arc<T>),
    /// The error as it came; a request answers with it until
    /// [`Metadata::refresh`](crate::Metadata::refresh) reads the part again.
    Failed(Error),
}

impl<T> Clone for Load<T> {
    fn clone(&self) -> Self {
        match self {
            Self::NotLoaded => Self::NotLoaded,
            Self::Loading => Self::Loading,
            Self::Loaded(value) => Self::Loaded(Arc::clone(value)),
            Self::Failed(error) => Self::Failed(error.clone()),
        }
    }
}

impl<T> Load<T> {
    pub fn loaded(&self) -> Option<&Arc<T>> {
        match self {
            Self::Loaded(value) => Some(value),
            _ => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }
}

/// Namespaces; for each, its relations and the sizes of its tables; for each relation, its columns,
/// details, references, triggers and properties, each read on its own. DDL is never kept.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    namespaces: Load<Vec<Namespace>>,
    contents: BTreeMap<String, Arc<NamespaceContents>>,
}

#[derive(Debug, Clone, Default)]
struct NamespaceContents {
    relations: Load<Vec<Relation>>,
    sizes: Load<BTreeMap<String, TableSize>>,
    by_name: BTreeMap<String, RelationContents>,
}

#[derive(Debug, Clone, Default)]
struct RelationContents {
    columns: Load<Vec<ColumnInfo>>,
    details: Load<RelationDetails>,
    references: Load<Vec<Reference>>,
    triggers: Load<Vec<TriggerInfo>>,
    properties: Load<RelationProperties>,
}

impl Catalog {
    pub fn namespaces(&self) -> Load<Vec<Namespace>> {
        self.namespaces.clone()
    }

    pub fn relations(&self, namespace: &str) -> Load<Vec<Relation>> {
        self.contents
            .get(namespace)
            .map(|contents| contents.relations.clone())
            .unwrap_or_default()
    }

    /// The size of each table of the namespace that has one.
    pub fn sizes(&self, namespace: &str) -> Load<BTreeMap<String, TableSize>> {
        self.contents
            .get(namespace)
            .map(|contents| contents.sizes.clone())
            .unwrap_or_default()
    }

    pub fn columns(&self, namespace: &str, relation: &str) -> Load<Vec<ColumnInfo>> {
        self.relation(namespace, relation)
            .map(|contents| contents.columns.clone())
            .unwrap_or_default()
    }

    pub fn details(&self, namespace: &str, relation: &str) -> Load<RelationDetails> {
        self.relation(namespace, relation)
            .map(|contents| contents.details.clone())
            .unwrap_or_default()
    }

    /// Foreign keys of other relations that point at this one.
    pub fn references(&self, namespace: &str, relation: &str) -> Load<Vec<Reference>> {
        self.relation(namespace, relation)
            .map(|contents| contents.references.clone())
            .unwrap_or_default()
    }

    pub fn triggers(&self, namespace: &str, relation: &str) -> Load<Vec<TriggerInfo>> {
        self.relation(namespace, relation)
            .map(|contents| contents.triggers.clone())
            .unwrap_or_default()
    }

    pub fn properties(&self, namespace: &str, relation: &str) -> Load<RelationProperties> {
        self.relation(namespace, relation)
            .map(|contents| contents.properties.clone())
            .unwrap_or_default()
    }

    /// Bytes the cache holds, by the same kind of count as
    /// [`ResultBuffer::estimated_bytes`](crate::ResultBuffer::estimated_bytes): the size of
    /// each value plus what it points to, plus map entries.
    pub fn estimated_bytes(&self) -> usize {
        let mut bytes = size_of::<Self>() + load_bytes(&self.namespaces, namespaces_bytes);
        for (name, contents) in &self.contents {
            bytes += entry::<String, Arc<NamespaceContents>>() + text(name);
            bytes += ARC + size_of::<NamespaceContents>();
            bytes += load_bytes(&contents.relations, relations_bytes);
            bytes += load_bytes(&contents.sizes, sizes_bytes);
            for (name, relation) in &contents.by_name {
                bytes += entry::<String, RelationContents>() + text(name);
                bytes += load_bytes(&relation.columns, columns_bytes);
                bytes += load_bytes(&relation.details, details_bytes);
                bytes += load_bytes(&relation.references, references_bytes);
                bytes += load_bytes(&relation.triggers, triggers_bytes);
                bytes += load_bytes(&relation.properties, properties_bytes);
            }
        }
        bytes
    }

    fn relation(&self, namespace: &str, relation: &str) -> Option<&RelationContents> {
        self.contents.get(namespace)?.by_name.get(relation)
    }

    pub(crate) fn set_namespaces(&mut self, load: Load<Vec<Namespace>>) {
        self.namespaces = load;
    }

    pub(crate) fn set_relations(&mut self, namespace: &str, load: Load<Vec<Relation>>) {
        self.namespace_mut(namespace).relations = load;
    }

    pub(crate) fn set_sizes(&mut self, namespace: &str, load: Load<BTreeMap<String, TableSize>>) {
        self.namespace_mut(namespace).sizes = load;
    }

    /// The size Properties read for one table, in place of the one the namespace read gave;
    /// nothing when the namespace's sizes are not loaded.
    pub(crate) fn set_size(&mut self, namespace: &str, relation: &str, size: TableSize) {
        if let Load::Loaded(sizes) = self.sizes(namespace) {
            let mut sizes = BTreeMap::clone(&sizes);
            sizes.insert(relation.to_owned(), size);
            self.set_sizes(namespace, Load::Loaded(Arc::new(sizes)));
        }
    }

    pub(crate) fn set_columns(
        &mut self,
        namespace: &str,
        relation: &str,
        load: Load<Vec<ColumnInfo>>,
    ) {
        self.relation_mut(namespace, relation).columns = load;
    }

    pub(crate) fn set_details(
        &mut self,
        namespace: &str,
        relation: &str,
        load: Load<RelationDetails>,
    ) {
        self.relation_mut(namespace, relation).details = load;
    }

    pub(crate) fn set_references(
        &mut self,
        namespace: &str,
        relation: &str,
        load: Load<Vec<Reference>>,
    ) {
        self.relation_mut(namespace, relation).references = load;
    }

    pub(crate) fn set_triggers(
        &mut self,
        namespace: &str,
        relation: &str,
        load: Load<Vec<TriggerInfo>>,
    ) {
        self.relation_mut(namespace, relation).triggers = load;
    }

    pub(crate) fn set_properties(
        &mut self,
        namespace: &str,
        relation: &str,
        load: Load<RelationProperties>,
    ) {
        self.relation_mut(namespace, relation).properties = load;
    }

    /// The namespace's relations and everything under them.
    pub(crate) fn forget_namespace(&mut self, namespace: &str) {
        self.contents.remove(namespace);
    }

    pub(crate) fn forget_relation(&mut self, namespace: &str, relation: &str) {
        if self
            .contents
            .get(namespace)
            .is_some_and(|contents| contents.by_name.contains_key(relation))
        {
            self.namespace_mut(namespace).by_name.remove(relation);
        }
    }

    fn namespace_mut(&mut self, namespace: &str) -> &mut NamespaceContents {
        Arc::make_mut(self.contents.entry(namespace.to_owned()).or_default())
    }

    fn relation_mut(&mut self, namespace: &str, relation: &str) -> &mut RelationContents {
        self.namespace_mut(namespace)
            .by_name
            .entry(relation.to_owned())
            .or_default()
    }
}

/// One map entry in its B-tree node. A node has room for 11; filled in name order, as the
/// schema tree reads, a node is left a little over half full, so an entry takes about 1.8
/// slots.
fn entry<K, V>() -> usize {
    (size_of::<K>() + size_of::<V>()) * 9 / 5
}

/// The two counts in front of an `Arc`'s value.
const ARC: usize = 2 * size_of::<usize>();

fn text(text: &String) -> usize {
    text.capacity()
}

fn optional(text: &Option<String>) -> usize {
    text.as_ref().map_or(0, String::capacity)
}

fn texts(texts: &Vec<String>) -> usize {
    texts.capacity() * size_of::<String>() + texts.iter().map(String::capacity).sum::<usize>()
}

fn load_bytes<T>(load: &Load<T>, inner: impl Fn(&T) -> usize) -> usize {
    match load {
        Load::Loaded(value) => ARC + size_of::<T>() + inner(value),
        Load::Failed(error) => error.to_string().len(),
        Load::NotLoaded | Load::Loading => 0,
    }
}

fn items<T>(items: &Vec<T>, each: impl Fn(&T) -> usize) -> usize {
    items.capacity() * size_of::<T>() + items.iter().map(each).sum::<usize>()
}

fn namespaces_bytes(namespaces: &Vec<Namespace>) -> usize {
    items(namespaces, |n| text(&n.name))
}

fn relations_bytes(relations: &Vec<Relation>) -> usize {
    items(relations, |r| text(&r.name) + optional(&r.comment))
}

fn columns_bytes(columns: &Vec<ColumnInfo>) -> usize {
    items(columns, column_heap)
}

fn column_heap(c: &ColumnInfo) -> usize {
    text(&c.name)
        + text(&c.type_name)
        + optional(&c.default)
        + optional(&c.comment)
        + optional(&c.collation)
        + c.generated.as_ref().map_or(0, |g| optional(&g.expression))
}

fn details_bytes(details: &RelationDetails) -> usize {
    columns_bytes(&details.columns)
        + items(&details.indexes, index_heap)
        + items(&details.keys, key_heap)
}

fn index_heap(index: &IndexInfo) -> usize {
    text(&index.name)
        + texts(&index.columns)
        + optional(&index.method)
        + index.descending.capacity()
        + texts(&index.include)
        + optional(&index.predicate)
}

fn key_heap(key: &KeyInfo) -> usize {
    let kind = match &key.kind {
        KeyKind::Foreign {
            namespace,
            relation,
            columns,
            ..
        } => text(namespace) + text(relation) + texts(columns),
        KeyKind::Check { expression, .. } => text(expression),
        KeyKind::Primary | KeyKind::Unique => 0,
    };
    optional(&key.name) + texts(&key.columns) + kind
}

fn references_bytes(references: &Vec<Reference>) -> usize {
    items(references, |r| {
        optional(&r.name)
            + text(&r.namespace)
            + text(&r.relation)
            + texts(&r.columns)
            + texts(&r.referenced)
    })
}

fn triggers_bytes(triggers: &Vec<TriggerInfo>) -> usize {
    items(triggers, |t| {
        text(&t.name)
            + t.events.capacity() * size_of::<TriggerEvent>()
            + optional(&t.definition)
            + optional(&t.function)
    })
}

fn sizes_bytes(sizes: &BTreeMap<String, TableSize>) -> usize {
    sizes
        .keys()
        .map(|name| entry::<String, TableSize>() + text(name))
        .sum()
}

fn properties_bytes(properties: &RelationProperties) -> usize {
    optional(&properties.comment)
        + optional(&properties.created)
        + optional(&properties.modified)
        + items(&properties.extra, |(label, value)| {
            text(label) + text(value)
        })
        + properties.limits.capacity() * size_of::<MetadataLimit>()
}
