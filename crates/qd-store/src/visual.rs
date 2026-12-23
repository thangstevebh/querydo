//! The canvases of the Visual tab: one file per connection,
//! `<data_dir>/visual/<connection-id>.json`, in a file format of its own that turns into
//! `qd_sql::visual::Query` and back.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use qd_sql::visual::{
    ColumnRef, Condition, Field, FieldValue, Group, Grouping, Join, JoinKind, Op, Operand, Query,
    Sort, Source, SourceBody, SourceColumn, SourceId, Table, Test,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::StoreError;
use crate::private::{create_dir, hold_lock, read_json, write_file};
use crate::store::ConnectionId;
use crate::workspace::data_dir;

pub const VISUAL_VERSION: i64 = 1;

const LOCK_NAME: &str = "visual.lock";

/// The canvases of one connection. A canvas this version cannot read (written by a later one)
/// is not listed, and is written back as it was.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Canvases {
    pub canvases: Vec<Canvas>,
    unread: Vec<Value>,
    extra: Map<String, Value>,
}

impl Canvases {
    pub fn get(&self, namespace: &str, table: &str) -> Option<&Canvas> {
        self.canvases
            .iter()
            .find(|canvas| canvas.namespace == namespace && canvas.table == table)
    }

    /// Puts `canvas` in place of the one of its table, unread or not.
    pub fn set(&mut self, canvas: Canvas) {
        self.unread
            .retain(|raw| !names(raw, &canvas.namespace, &canvas.table));
        match self
            .canvases
            .iter_mut()
            .find(|old| old.namespace == canvas.namespace && old.table == canvas.table)
        {
            Some(old) => *old = canvas,
            None => self.canvases.push(canvas),
        }
    }

    /// Whether there was one.
    pub fn remove(&mut self, namespace: &str, table: &str) -> bool {
        let before = self.canvases.len() + self.unread.len();
        self.canvases
            .retain(|canvas| canvas.namespace != namespace || canvas.table != table);
        self.unread.retain(|raw| !names(raw, namespace, table));
        before != self.canvases.len() + self.unread.len()
    }

    /// Canvases kept but not read: written by a later version.
    pub fn unread(&self) -> usize {
        self.unread.len()
    }

    /// Whether the canvas of this table is one of those: [`Canvases::set`] would lose it.
    pub fn is_unread(&self, namespace: &str, table: &str) -> bool {
        self.unread.iter().any(|raw| names(raw, namespace, table))
    }
}

fn names(raw: &Value, namespace: &str, table: &str) -> bool {
    raw.get("namespace").and_then(Value::as_str) == Some(namespace)
        && raw.get("table").and_then(Value::as_str) == Some(table)
}

/// The canvas of one table.
#[derive(Debug, Clone, PartialEq)]
pub struct Canvas {
    pub namespace: String,
    pub table: String,
    /// Tables hold only the columns the canvas uses, with their type when saved, and no keys:
    /// `qd_sql::visual::drift` reads the rest from the server.
    pub query: Query,
    pub view: View,
    extra: Map<String, Value>,
}

impl Canvas {
    pub fn new(namespace: impl Into<String>, table: impl Into<String>, query: Query) -> Self {
        Self {
            namespace: namespace.into(),
            table: table.into(),
            query,
            view: View::default(),
            extra: Map::new(),
        }
    }
}

/// Where things are on a canvas, and on the canvas of each subquery box in it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    pub layout: CanvasLayout,
    pub children: BTreeMap<SourceId, View>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CanvasLayout {
    /// By source, so a new alias moves nothing.
    pub boxes: BTreeMap<SourceId, BoxPlace>,
    pub result: [f32; 2],
    pub filter: [f32; 2],
    pub zoom: f32,
    pub scroll: [f32; 2],
    extra: Map<String, Value>,
}

impl Default for CanvasLayout {
    fn default() -> Self {
        Self {
            boxes: BTreeMap::new(),
            result: [0.0, 0.0],
            filter: [0.0, 0.0],
            zoom: 1.0,
            scroll: [0.0, 0.0],
            extra: Map::new(),
        }
    }
}

/// `[x, y]`, or `[x, y, height]` once the user has dragged the box's height.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<f32>", into = "Vec<f32>")]
pub struct BoxPlace {
    pub x: f32,
    pub y: f32,
    pub height: Option<f32>,
}

impl TryFrom<Vec<f32>> for BoxPlace {
    type Error = String;

    fn try_from(numbers: Vec<f32>) -> Result<Self, Self::Error> {
        match numbers[..] {
            [x, y] => Ok(Self { x, y, height: None }),
            [x, y, height] => Ok(Self {
                x,
                y,
                height: Some(height),
            }),
            _ => Err("a box is [x, y] or [x, y, height]".to_owned()),
        }
    }
}

impl From<BoxPlace> for Vec<f32> {
    fn from(place: BoxPlace) -> Self {
        let mut numbers = vec![place.x, place.y];
        numbers.extend(place.height);
        numbers
    }
}

/// One app's hold on the canvas folder, like the query folder: while it lives, `visual.lock`
/// is locked. `Send + Sync`.
#[derive(Debug)]
pub struct VisualStore {
    dir: PathBuf,
    _lock: File,
}

impl VisualStore {
    /// `<data_dir>/visual` (see [`data_dir`]).
    pub fn open_default() -> Result<Self, StoreError> {
        Self::open(data_dir()?.join("visual"))
    }

    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let dir = dir.into();
        create_dir(&dir)?;
        let lock = hold_lock(&dir, LOCK_NAME)?;
        Ok(Self { dir, _lock: lock })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path(&self, connection: ConnectionId) -> PathBuf {
        self.dir.join(format!("{connection}.json"))
    }

    /// No file is no canvas. A broken file is [`StoreError::Invalid`], one of a later version
    /// [`StoreError::Newer`]; either way the file stays as it is.
    pub fn load(&self, connection: ConnectionId) -> Result<Canvases, StoreError> {
        let raw: Option<RawFile> = read_json(&self.path(connection), VISUAL_VERSION)?;
        Ok(raw.map(Canvases::from).unwrap_or_default())
    }

    /// Refused, with the error `load` gives, while the file there cannot be read: a canvas the
    /// user could not see is never written over.
    pub fn save(&self, connection: ConnectionId, canvases: &Canvases) -> Result<(), StoreError> {
        let path = self.path(connection);
        read_json::<RawFile>(&path, VISUAL_VERSION)?;
        let mut text =
            serde_json::to_string_pretty(&RawFile::from(canvases)).expect("canvases are JSON");
        text.push('\n');
        write_file(&path, text)
    }

    /// Removes the file of a deleted connection. Whether there was one.
    pub fn forget(&self, connection: ConnectionId) -> Result<bool, StoreError> {
        let path = self.path(connection);
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(StoreError::Io { path, source }),
        }
    }
}

// ---- The file ----

#[derive(Serialize, Deserialize)]
struct RawFile {
    version: i64,
    #[serde(default)]
    canvases: Vec<Value>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl From<RawFile> for Canvases {
    fn from(raw: RawFile) -> Self {
        let mut canvases = Canvases {
            extra: raw.extra,
            ..Canvases::default()
        };
        for value in raw.canvases {
            let canvas = serde_json::from_value::<RawCanvas>(value.clone())
                .ok()
                .and_then(|raw| Canvas::try_from(raw).ok());
            match canvas {
                Some(canvas) => canvases.canvases.push(canvas),
                None => canvases.unread.push(value),
            }
        }
        canvases
    }
}

impl From<&Canvases> for RawFile {
    fn from(canvases: &Canvases) -> Self {
        let mut list: Vec<Value> = canvases
            .canvases
            .iter()
            .map(|canvas| serde_json::to_value(RawCanvas::from(canvas)).expect("plain JSON"))
            .collect();
        list.extend(canvases.unread.iter().cloned());
        Self {
            version: VISUAL_VERSION,
            canvases: list,
            extra: canvases.extra.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct RawCanvas {
    namespace: String,
    table: String,
    query: RawQuery,
    #[serde(default)]
    layout: RawLayout,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    children: BTreeMap<u32, RawView>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// A source or a row that names neither or both of what it may be.
struct Unreadable;

impl TryFrom<RawCanvas> for Canvas {
    type Error = Unreadable;

    fn try_from(raw: RawCanvas) -> Result<Self, Unreadable> {
        Ok(Self {
            namespace: raw.namespace,
            table: raw.table,
            query: raw.query.try_into()?,
            view: RawView {
                layout: raw.layout,
                children: raw.children,
            }
            .into(),
            extra: raw.extra,
        })
    }
}

impl From<&Canvas> for RawCanvas {
    fn from(canvas: &Canvas) -> Self {
        let view = RawView::from(&canvas.view);
        Self {
            namespace: canvas.namespace.clone(),
            table: canvas.table.clone(),
            query: saved(&canvas.query),
            layout: view.layout,
            children: view.children,
            extra: canvas.extra.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct RawView {
    #[serde(default)]
    layout: RawLayout,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    children: BTreeMap<u32, RawView>,
}

impl From<RawView> for View {
    fn from(raw: RawView) -> Self {
        Self {
            layout: raw.layout.into(),
            children: raw
                .children
                .into_iter()
                .map(|(id, view)| (SourceId(id), view.into()))
                .collect(),
        }
    }
}

impl From<&View> for RawView {
    fn from(view: &View) -> Self {
        Self {
            layout: (&view.layout).into(),
            children: view
                .children
                .iter()
                .map(|(id, view)| (id.0, view.into()))
                .collect(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct RawLayout {
    #[serde(default)]
    boxes: BTreeMap<u32, BoxPlace>,
    #[serde(default)]
    result: [f32; 2],
    #[serde(default)]
    filter: [f32; 2],
    #[serde(default = "one")]
    zoom: f32,
    #[serde(default)]
    scroll: [f32; 2],
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn one() -> f32 {
    1.0
}

impl Default for RawLayout {
    fn default() -> Self {
        (&CanvasLayout::default()).into()
    }
}

impl From<RawLayout> for CanvasLayout {
    fn from(raw: RawLayout) -> Self {
        Self {
            boxes: raw
                .boxes
                .into_iter()
                .map(|(id, place)| (SourceId(id), place))
                .collect(),
            result: raw.result,
            filter: raw.filter,
            zoom: raw.zoom,
            scroll: raw.scroll,
            extra: raw.extra,
        }
    }
}

impl From<&CanvasLayout> for RawLayout {
    fn from(layout: &CanvasLayout) -> Self {
        Self {
            boxes: layout
                .boxes
                .iter()
                .map(|(id, place)| (id.0, *place))
                .collect(),
            result: layout.result,
            filter: layout.filter,
            zoom: layout.zoom,
            scroll: layout.scroll,
            extra: layout.extra.clone(),
        }
    }
}

// ---- The query, as the file has it ----
//
// A key this version does not know makes the canvas unread, so it is kept whole rather than
// written back without it.

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawQuery {
    sources: Vec<RawSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    joins: Vec<RawJoin>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fields: Vec<RawField>,
    #[serde(default)]
    filter: RawGroup,
    #[serde(default)]
    distinct: bool,
    #[serde(default)]
    limit: Option<u64>,
    #[serde(default)]
    offset: Option<u64>,
}

/// One of `table` and `subquery`: serde's `flatten` would let unknown keys through.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSource {
    id: u32,
    alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    table: Option<RawTable>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subquery: Option<Box<RawQuery>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTable {
    namespace: String,
    name: String,
    #[serde(default)]
    columns: Vec<RawColumn>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawColumn {
    name: String,
    #[serde(rename = "type")]
    type_name: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawJoin {
    source: u32,
    kind: RawJoinKind,
    #[serde(default)]
    on: RawGroup,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RawJoinKind {
    Inner,
    Left,
    Right,
    Full,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGroup {
    #[serde(default)]
    any: bool,
    #[serde(default)]
    items: Vec<RawCondition>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RawCondition {
    Test { column: RawColumnRef, test: RawTest },
    Exists { negated: bool, query: Box<RawQuery> },
    Custom(String),
    Group(RawGroup),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawColumnRef {
    source: u32,
    column: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RawTest {
    Compare { op: RawOp, right: RawOperand },
    Between { low: RawOperand, high: RawOperand },
    In { values: Vec<String>, negated: bool },
    Null { negated: bool },
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RawOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Like,
    NotDistinct,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RawOperand {
    Column(RawColumnRef),
    Value(String),
}

/// One of `column` and `expression`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawField {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    column: Option<RawColumnRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expression: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    name: String,
    show: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sort: Option<RawSort>,
    #[serde(default)]
    group: RawGrouping,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    filter: Option<RawTest>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSort {
    #[serde(default)]
    descending: bool,
    rank: u32,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RawGrouping {
    #[default]
    None,
    GroupBy,
    Day,
    Month,
    Year,
    Count,
    CountDistinct,
    CountIf(RawTest),
    Sum,
    Avg,
    Min,
    Max,
    List,
}

/// The query as saved: a table keeps only the columns some part of the tree uses.
fn saved(query: &Query) -> RawQuery {
    let mut used = HashSet::new();
    query.each_query(&mut |query| {
        for join in &query.joins {
            group_refs(&join.on, &mut used);
        }
        group_refs(&query.filter, &mut used);
        for field in &query.fields {
            if let FieldValue::Column(column) = &field.value {
                used.insert(column.clone());
            }
            if let Grouping::CountIf(test) = &field.group {
                test_refs(test, &mut used);
            }
            if let Some(test) = &field.filter {
                test_refs(test, &mut used);
            }
        }
    });
    raw_query(query, &used)
}

fn group_refs(group: &Group, used: &mut HashSet<ColumnRef>) {
    for item in &group.items {
        match item {
            Condition::Test { column, test } => {
                used.insert(column.clone());
                test_refs(test, used);
            }
            Condition::Group(inner) => group_refs(inner, used),
            Condition::Exists { .. } | Condition::Custom(_) => {}
        }
    }
}

fn test_refs(test: &Test, used: &mut HashSet<ColumnRef>) {
    let operands = match test {
        Test::Compare { right, .. } => vec![right],
        Test::Between { low, high } => vec![low, high],
        Test::In { .. } | Test::Null { .. } => Vec::new(),
    };
    for operand in operands {
        if let Operand::Column(column) = operand {
            used.insert(column.clone());
        }
    }
}

fn raw_query(query: &Query, used: &HashSet<ColumnRef>) -> RawQuery {
    RawQuery {
        sources: query
            .sources
            .iter()
            .map(|source| RawSource {
                id: source.id.0,
                alias: source.alias.clone(),
                table: match &source.body {
                    SourceBody::Table(table) => Some(RawTable {
                        namespace: table.namespace.clone(),
                        name: table.name.clone(),
                        columns: table
                            .columns
                            .iter()
                            .filter(|column| {
                                used.contains(&ColumnRef {
                                    source: source.id,
                                    column: column.name.clone(),
                                })
                            })
                            .map(|column| RawColumn {
                                name: column.name.clone(),
                                type_name: column.type_name.clone(),
                            })
                            .collect(),
                    }),
                    SourceBody::Subquery(_) => None,
                },
                subquery: match &source.body {
                    SourceBody::Table(_) => None,
                    SourceBody::Subquery(inner) => Some(Box::new(raw_query(inner, used))),
                },
            })
            .collect(),
        joins: query
            .joins
            .iter()
            .map(|join| RawJoin {
                source: join.source.0,
                kind: match join.kind {
                    JoinKind::Inner => RawJoinKind::Inner,
                    JoinKind::Left => RawJoinKind::Left,
                    JoinKind::Right => RawJoinKind::Right,
                    JoinKind::Full => RawJoinKind::Full,
                },
                on: raw_group(&join.on, used),
            })
            .collect(),
        fields: query.fields.iter().map(raw_field).collect(),
        filter: raw_group(&query.filter, used),
        distinct: query.distinct,
        limit: query.limit,
        offset: query.offset,
    }
}

fn raw_group(group: &Group, used: &HashSet<ColumnRef>) -> RawGroup {
    RawGroup {
        any: group.any,
        items: group
            .items
            .iter()
            .map(|item| match item {
                Condition::Test { column, test } => RawCondition::Test {
                    column: raw_ref(column),
                    test: raw_test(test),
                },
                Condition::Exists { negated, query } => RawCondition::Exists {
                    negated: *negated,
                    query: Box::new(raw_query(query, used)),
                },
                Condition::Custom(text) => RawCondition::Custom(text.clone()),
                Condition::Group(inner) => RawCondition::Group(raw_group(inner, used)),
            })
            .collect(),
    }
}

fn raw_ref(column: &ColumnRef) -> RawColumnRef {
    RawColumnRef {
        source: column.source.0,
        column: column.column.clone(),
    }
}

fn raw_test(test: &Test) -> RawTest {
    match test {
        Test::Compare { op, right } => RawTest::Compare {
            op: match op {
                Op::Eq => RawOp::Eq,
                Op::Ne => RawOp::Ne,
                Op::Lt => RawOp::Lt,
                Op::Le => RawOp::Le,
                Op::Gt => RawOp::Gt,
                Op::Ge => RawOp::Ge,
                Op::Like => RawOp::Like,
                Op::NotDistinct => RawOp::NotDistinct,
            },
            right: raw_operand(right),
        },
        Test::Between { low, high } => RawTest::Between {
            low: raw_operand(low),
            high: raw_operand(high),
        },
        Test::In { values, negated } => RawTest::In {
            values: values.clone(),
            negated: *negated,
        },
        Test::Null { negated } => RawTest::Null { negated: *negated },
    }
}

fn raw_operand(operand: &Operand) -> RawOperand {
    match operand {
        Operand::Column(column) => RawOperand::Column(raw_ref(column)),
        Operand::Value(text) => RawOperand::Value(text.clone()),
    }
}

fn raw_field(field: &Field) -> RawField {
    RawField {
        column: match &field.value {
            FieldValue::Column(column) => Some(raw_ref(column)),
            FieldValue::Expression(_) => None,
        },
        expression: match &field.value {
            FieldValue::Column(_) => None,
            FieldValue::Expression(text) => Some(text.clone()),
        },
        name: field.name.clone(),
        show: field.show,
        sort: field.sort.map(|sort| RawSort {
            descending: sort.descending,
            rank: sort.rank,
        }),
        group: match &field.group {
            Grouping::None => RawGrouping::None,
            Grouping::GroupBy => RawGrouping::GroupBy,
            Grouping::Day => RawGrouping::Day,
            Grouping::Month => RawGrouping::Month,
            Grouping::Year => RawGrouping::Year,
            Grouping::Count => RawGrouping::Count,
            Grouping::CountDistinct => RawGrouping::CountDistinct,
            Grouping::CountIf(test) => RawGrouping::CountIf(raw_test(test)),
            Grouping::Sum => RawGrouping::Sum,
            Grouping::Avg => RawGrouping::Avg,
            Grouping::Min => RawGrouping::Min,
            Grouping::Max => RawGrouping::Max,
            Grouping::List => RawGrouping::List,
        },
        filter: field.filter.as_ref().map(raw_test),
    }
}

impl TryFrom<RawQuery> for Query {
    type Error = Unreadable;

    fn try_from(raw: RawQuery) -> Result<Self, Unreadable> {
        Ok(Self {
            sources: raw
                .sources
                .into_iter()
                .map(Source::try_from)
                .collect::<Result<_, _>>()?,
            joins: raw
                .joins
                .into_iter()
                .map(Join::try_from)
                .collect::<Result<_, _>>()?,
            fields: raw
                .fields
                .into_iter()
                .map(Field::try_from)
                .collect::<Result<_, _>>()?,
            filter: raw.filter.try_into()?,
            distinct: raw.distinct,
            limit: raw.limit,
            offset: raw.offset,
        })
    }
}

impl TryFrom<RawSource> for Source {
    type Error = Unreadable;

    fn try_from(raw: RawSource) -> Result<Self, Unreadable> {
        Ok(Self {
            id: SourceId(raw.id),
            alias: raw.alias,
            body: match (raw.table, raw.subquery) {
                (Some(table), None) => SourceBody::Table(Table {
                    namespace: table.namespace,
                    name: table.name,
                    columns: table
                        .columns
                        .into_iter()
                        .map(|column| SourceColumn {
                            name: column.name,
                            type_name: column.type_name,
                        })
                        .collect(),
                    unique_keys: Vec::new(),
                    missing: false,
                }),
                (None, Some(query)) => SourceBody::Subquery(Box::new((*query).try_into()?)),
                _ => return Err(Unreadable),
            },
        })
    }
}

impl TryFrom<RawJoin> for Join {
    type Error = Unreadable;

    fn try_from(raw: RawJoin) -> Result<Self, Unreadable> {
        Ok(Self {
            source: SourceId(raw.source),
            kind: match raw.kind {
                RawJoinKind::Inner => JoinKind::Inner,
                RawJoinKind::Left => JoinKind::Left,
                RawJoinKind::Right => JoinKind::Right,
                RawJoinKind::Full => JoinKind::Full,
            },
            on: raw.on.try_into()?,
        })
    }
}

impl TryFrom<RawGroup> for Group {
    type Error = Unreadable;

    fn try_from(raw: RawGroup) -> Result<Self, Unreadable> {
        Ok(Self {
            any: raw.any,
            items: raw
                .items
                .into_iter()
                .map(|item| {
                    Ok(match item {
                        RawCondition::Test { column, test } => Condition::Test {
                            column: column.into(),
                            test: test.into(),
                        },
                        RawCondition::Exists { negated, query } => Condition::Exists {
                            negated,
                            query: Box::new((*query).try_into()?),
                        },
                        RawCondition::Custom(text) => Condition::Custom(text),
                        RawCondition::Group(group) => Condition::Group(group.try_into()?),
                    })
                })
                .collect::<Result<_, _>>()?,
        })
    }
}

impl From<RawColumnRef> for ColumnRef {
    fn from(raw: RawColumnRef) -> Self {
        Self {
            source: SourceId(raw.source),
            column: raw.column,
        }
    }
}

impl From<RawTest> for Test {
    fn from(raw: RawTest) -> Self {
        match raw {
            RawTest::Compare { op, right } => Test::Compare {
                op: match op {
                    RawOp::Eq => Op::Eq,
                    RawOp::Ne => Op::Ne,
                    RawOp::Lt => Op::Lt,
                    RawOp::Le => Op::Le,
                    RawOp::Gt => Op::Gt,
                    RawOp::Ge => Op::Ge,
                    RawOp::Like => Op::Like,
                    RawOp::NotDistinct => Op::NotDistinct,
                },
                right: right.into(),
            },
            RawTest::Between { low, high } => Test::Between {
                low: low.into(),
                high: high.into(),
            },
            RawTest::In { values, negated } => Test::In { values, negated },
            RawTest::Null { negated } => Test::Null { negated },
        }
    }
}

impl From<RawOperand> for Operand {
    fn from(raw: RawOperand) -> Self {
        match raw {
            RawOperand::Column(column) => Operand::Column(column.into()),
            RawOperand::Value(text) => Operand::Value(text),
        }
    }
}

impl TryFrom<RawField> for Field {
    type Error = Unreadable;

    fn try_from(raw: RawField) -> Result<Self, Unreadable> {
        Ok(Self {
            value: match (raw.column, raw.expression) {
                (Some(column), None) => FieldValue::Column(column.into()),
                (None, Some(text)) => FieldValue::Expression(text),
                _ => return Err(Unreadable),
            },
            name: raw.name,
            show: raw.show,
            sort: raw.sort.map(|sort| Sort {
                descending: sort.descending,
                rank: sort.rank,
            }),
            group: match raw.group {
                RawGrouping::None => Grouping::None,
                RawGrouping::GroupBy => Grouping::GroupBy,
                RawGrouping::Day => Grouping::Day,
                RawGrouping::Month => Grouping::Month,
                RawGrouping::Year => Grouping::Year,
                RawGrouping::Count => Grouping::Count,
                RawGrouping::CountDistinct => Grouping::CountDistinct,
                RawGrouping::CountIf(test) => Grouping::CountIf(test.into()),
                RawGrouping::Sum => Grouping::Sum,
                RawGrouping::Avg => Grouping::Avg,
                RawGrouping::Min => Grouping::Min,
                RawGrouping::Max => Grouping::Max,
                RawGrouping::List => Grouping::List,
            },
            filter: raw.filter.map(Test::from),
        })
    }
}
