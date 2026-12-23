use qd_core::{KeyKind, RelationDetails};

/// What a Visual canvas holds: the boxes, the joins between them, the Result box and the Filter
/// box. A subquery, in `from` or under Has rows in, is a `Query` of its own, one level down.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    /// The base table first (`from`), then the others in the order added.
    pub sources: Vec<Source>,
    /// One per source after the first. Written in this order, unless a join needs a source
    /// that a later one brings.
    pub joins: Vec<Join>,
    /// The rows of the Result box, in order.
    pub fields: Vec<Field>,
    /// The Filter box; `and`-ed with the fields' own filters.
    pub filter: Group,
    pub distinct: bool,
    pub limit: Option<u64>,
    /// Rows skipped; only with a limit and a sort.
    pub offset: Option<u64>,
}

/// Fixed for the life of a source, unique in the whole tree of queries; the alias may change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceId(pub u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub id: SourceId,
    /// Unique in the whole tree, case aside (`check_alias`).
    pub alias: String,
    pub body: SourceBody,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceBody {
    Table(Table),
    Subquery(Box<Query>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    pub namespace: String,
    pub name: String,
    /// As the server lists them; a saved canvas holds only those it uses until `drift` fills
    /// in the rest.
    pub columns: Vec<SourceColumn>,
    /// Primary key, unique keys, and unique indexes the server uses that have no `where` and no
    /// expression, each as column names. From metadata, never saved.
    pub unique_keys: Vec<Vec<String>>,
    /// The server has no such table any more (`drift`).
    pub missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceColumn {
    pub name: String,
    /// The server's text, as `ColumnInfo::type_name`.
    pub type_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Join {
    pub source: SourceId,
    pub kind: JoinKind,
    pub on: Group,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ColumnRef {
    pub source: SourceId,
    pub column: String,
}

/// All of (`and`) or Any of (`or`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Group {
    pub any: bool,
    pub items: Vec<Condition>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    Test {
        column: ColumnRef,
        test: Test,
    },
    /// Has rows in / Has no rows in: `exists`. Its conditions may use the sources of the
    /// queries around it.
    Exists {
        negated: bool,
        query: Box<Query>,
    },
    /// SQL the user typed, written as it is.
    Custom(String),
    Group(Group),
}

/// What a value is tested against: in a join, the Filter box, a Filter cell, Count if.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Test {
    Compare { op: Op, right: Operand },
    Between { low: Operand, high: Operand },
    In { values: Vec<String>, negated: bool },
    Null { negated: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Like,
    /// Equal, `NULL` equal to `NULL`.
    NotDistinct,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operand {
    Column(ColumnRef),
    /// As typed; the app writes the literal.
    Value(String),
}

/// A row of the Result box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub value: FieldValue,
    /// Empty: the default (`default_name`).
    pub name: String,
    pub show: bool,
    pub sort: Option<Sort>,
    pub group: Grouping,
    /// Of the value the row shows: before grouping for a column, after it for a total.
    pub filter: Option<Test>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue {
    Column(ColumnRef),
    /// A computed column: SQL the user typed.
    Expression(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub descending: bool,
    /// Lower first; rows of equal rank in Result order.
    pub rank: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Grouping {
    None,
    GroupBy,
    Day,
    Month,
    Year,
    Count,
    CountDistinct,
    CountIf(Test),
    Sum,
    Avg,
    Min,
    Max,
    List,
}

impl Grouping {
    /// A total over the rows of a group, which a filter tests after grouping (`having`).
    pub fn is_total(&self) -> bool {
        matches!(
            self,
            Self::Count
                | Self::CountDistinct
                | Self::CountIf(_)
                | Self::Sum
                | Self::Avg
                | Self::Min
                | Self::Max
                | Self::List
        )
    }

    /// Rows that share the value make one group.
    pub fn is_key(&self) -> bool {
        matches!(self, Self::GroupBy | Self::Day | Self::Month | Self::Year)
    }
}

impl Query {
    /// A canvas of one table, as a Visual tab starts.
    pub fn of_table(id: SourceId, alias: impl Into<String>, table: Table) -> Self {
        Self {
            sources: vec![Source {
                id,
                alias: alias.into(),
                body: SourceBody::Table(table),
            }],
            ..Self::default()
        }
    }

    pub fn source(&self, id: SourceId) -> Option<&Source> {
        self.sources.iter().find(|source| source.id == id)
    }

    pub fn source_mut(&mut self, id: SourceId) -> Option<&mut Source> {
        self.sources.iter_mut().find(|source| source.id == id)
    }

    /// Whether some row groups or totals, so the other shown rows group too.
    pub fn is_grouped(&self) -> bool {
        self.fields
            .iter()
            .any(|field| field.group != Grouping::None)
    }

    /// The largest id in the tree, so a new source can take the next one.
    pub fn max_id(&self) -> Option<SourceId> {
        let mut max = None;
        self.each_query(&mut |query| {
            for source in &query.sources {
                max = max.max(Some(source.id));
            }
        });
        max
    }

    /// This query and every query under it, outer first.
    pub fn each_query<'a>(&'a self, visit: &mut impl FnMut(&'a Query)) {
        visit(self);
        for source in &self.sources {
            if let SourceBody::Subquery(query) = &source.body {
                query.each_query(visit);
            }
        }
        for join in &self.joins {
            join.on.each_exists(&mut |query| query.each_query(visit));
        }
        self.filter
            .each_exists(&mut |query| query.each_query(visit));
    }

    /// [`Query::each_query`], to change them.
    pub fn each_query_mut(&mut self, visit: &mut impl FnMut(&mut Query)) {
        visit(self);
        for source in &mut self.sources {
            if let SourceBody::Subquery(query) = &mut source.body {
                query.each_query_mut(visit);
            }
        }
        for join in &mut self.joins {
            join.on
                .each_exists_mut(&mut |query| query.each_query_mut(visit));
        }
        self.filter
            .each_exists_mut(&mut |query| query.each_query_mut(visit));
    }
}

impl Group {
    pub fn all(items: Vec<Condition>) -> Self {
        Self { any: false, items }
    }

    pub fn any(items: Vec<Condition>) -> Self {
        Self { any: true, items }
    }

    fn each_exists<'a>(&'a self, visit: &mut impl FnMut(&'a Query)) {
        for item in &self.items {
            match item {
                Condition::Exists { query, .. } => visit(query),
                Condition::Group(group) => group.each_exists(visit),
                Condition::Test { .. } | Condition::Custom(_) => {}
            }
        }
    }

    fn each_exists_mut(&mut self, visit: &mut impl FnMut(&mut Query)) {
        for item in &mut self.items {
            match item {
                Condition::Exists { query, .. } => visit(query),
                Condition::Group(group) => group.each_exists_mut(visit),
                Condition::Test { .. } | Condition::Custom(_) => {}
            }
        }
    }
}

impl Table {
    /// The columns and keys of `details` for a box of `namespace.name`.
    pub fn from_details(namespace: &str, name: &str, details: &RelationDetails) -> Self {
        Self {
            namespace: namespace.to_owned(),
            name: name.to_owned(),
            columns: details
                .columns
                .iter()
                .map(|column| SourceColumn {
                    name: column.name.clone(),
                    type_name: column.type_name.clone(),
                })
                .collect(),
            unique_keys: unique_keys(details),
            missing: false,
        }
    }

    pub fn column(&self, name: &str) -> Option<&SourceColumn> {
        self.columns.iter().find(|column| column.name == name)
    }
}

/// The primary key, the unique keys, and each unique index the server uses whose columns are
/// all plain columns and which has no `where`: a partial index or one on an expression does not
/// make the column values unique.
pub fn unique_keys(details: &RelationDetails) -> Vec<Vec<String>> {
    let is_column = |name: &String| details.columns.iter().any(|column| &column.name == name);
    let mut keys: Vec<Vec<String>> = Vec::new();
    let mut add = |columns: &[String]| {
        if !columns.is_empty()
            && columns.iter().all(is_column)
            && !keys.iter().any(|key| key == columns)
        {
            keys.push(columns.to_vec());
        }
    };
    for key in &details.keys {
        if matches!(key.kind, KeyKind::Primary | KeyKind::Unique) {
            add(&key.columns);
        }
    }
    for index in &details.indexes {
        if (index.unique || index.primary) && index.usable && index.predicate.is_none() {
            add(&index.columns);
        }
    }
    keys
}
