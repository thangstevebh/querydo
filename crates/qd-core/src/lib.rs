//! Data types shared by every querydo crate: values, columns, connection settings and errors.
//! Knows nothing about any particular database or user interface.

mod capabilities;
mod check;
mod config;
mod database;
mod error;
mod meta;
mod points;
mod text;
mod value;

pub use capabilities::{Capabilities, NamespaceKind};
pub use check::{Checked, Unchecked};
pub use config::{
    ConnectionConfig, DbKind, EXACT_FLOATS, ServerInfo, SshAuth, SshConfig, SshRoute, TlsConfig,
    TlsInfo, TlsMode, TransactionStatus, check_ssh_alias, expand_home,
};
pub use database::{Database, Login, Reach, ReachedBy};
pub use error::{
    ConnectErrorKind, DbError, Error, FilterField, FilterProblem, FilterProblemKind, Result,
    SshHop, SshSecret, SshStage, TlsProblem,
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
pub use text::value_text;
pub use value::{Column, ColumnOrigin, OtherValue, Row, Value};
