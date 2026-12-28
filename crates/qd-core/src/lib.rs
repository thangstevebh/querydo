//! Data types shared by every querydo crate: values, columns, connection settings and errors.
//! Knows nothing about any particular database or user interface.

mod capabilities;
mod check;
mod config;
mod database;
mod document_bulk;
mod document_collection;
mod document_edit;
mod document_index;
mod document_text;
mod documents;
mod error;
mod meta;
mod points;
mod servers;
mod text;
mod value;

pub use capabilities::{Capabilities, NamespaceKind};
pub use check::{Checked, Unchecked};
pub use config::{
    ConnectionConfig, DbKind, EXACT_FLOATS, ServerInfo, SshAuth, SshConfig, SshRoute, TlsConfig,
    TlsInfo, TlsMode, TransactionStatus, UrlRead, check_ssh_alias, expand_home,
};
pub use database::{Database, Login, Reach, ReachedBy, Reads};
pub use document_bulk::{
    BulkChange, BulkCommand, BulkSample, BulkWork, ChangeProblem, CollectionId, DocumentIds,
    GroupRefusal, GroupWritten, IdBatch, SampledAfter, SampledKey,
};
pub use document_collection::{CollectionFound, CollectionRefusal, CollectionUse, ViewsOn};
pub use document_edit::{
    ChangedKey, DocumentChange, DocumentInsert, DocumentStep, DocumentUpdate, DocumentValue,
    EditedText, NewDocument, NoDocumentEdit, RefusedWrites, TypedKind, ValueProblem, WriteRefusal,
    Written, steps_name,
};
pub use document_index::{
    IndexBuilding, IndexClash, IndexCommand, IndexDrop, IndexMade, IndexPart, IndexProblem,
    IndexRefusal, NewDocumentIndex,
};
pub use document_text::{
    ConditionProblem, DocumentComparison, DocumentTextOp, FileTools, FilterKind, IdFilter, LaidOut,
    MOST_IDS, MistakenKey, Name, NameText, NamesAt, NoIds, PipelineText, StageText, TextEdit,
    TextProblem, TextProblemKind,
};
pub use documents::{
    CollectionKind, CollectionName, CollectionSizes, DocumentBatch, DocumentBytes,
    DocumentCollection, DocumentColumn, DocumentIndex, DocumentNode, DocumentNodes, DocumentOrder,
    DocumentPlan, DocumentQuery, DocumentRead, IndexKey, JsonForm, KeyOrder, NodeClass, SeenKey,
    SeenKeys, may_be_data, path_name,
};
pub use error::{
    ConnectErrorKind, DbError, Error, FilterField, FilterProblem, FilterProblemKind, Result,
    SshHop, SshSecret, SshStage, StageProblem, StageProblemKind, TlsProblem,
};
pub use meta::{
    AutoKind, ColumnInfo, Deferrable, FkAction, Generated, IndexInfo, KeyInfo, KeyKind,
    MetadataLimit, Namespace, Reference, Relation, RelationColumn, RelationDetails, RelationKind,
    RelationProperties, TableSize, TriggerEvent, TriggerInfo, TriggerTiming,
};
pub use points::{
    CollectionInfo, Condition, FilterKey, FilterOp, FormFilter, IndexKind, JsonProblem, MapProblem,
    MapQuery, Neighbours, NotForm, PayloadIndex, Point, PointFilter, PointId, PointMap, PointOrder,
    PointQuery, PointVector, Range, Similar, TextMatch, ValueKind, VectorInfo, VectorValues,
};
pub use servers::{HostPort, ServerSet};
pub use text::value_text;
pub use value::{Column, ColumnOrigin, OtherValue, Row, Value};
