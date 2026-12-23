//! The Visual tab's query: the model of a canvas, the statement it makes on each database, what is
//! not yet complete, and what may count twice. No I/O: the caller fills in columns and keys from
//! metadata.

mod alias;
mod check;
mod edit;
mod kind;
mod model;
mod repeat;
mod scope;
mod value;
mod write;

pub use alias::{AliasProblem, check_alias, next_alias, rename_alias};
pub use check::{
    ConditionAt, MAX_DEPTH, Owner, Place, Problem, ProblemKind, Spot, Step, drift, problems,
};
pub use edit::{
    Link, add_linked, add_table, connect, hanging_from, is_ticked, links, remove_field,
    remove_source, set_sort, tick,
};
pub use kind::{Target, ValueKind, value_kind};
pub use model::{
    ColumnRef, Condition, Field, FieldValue, Group, Grouping, Join, JoinKind, Op, Operand, Query,
    Sort, Source, SourceBody, SourceColumn, SourceId, Table, Test, unique_keys,
};
pub use repeat::{Warning, WarningKind, warnings};
pub use scope::{OutputColumn, default_name, is_auto, output_columns, output_name, shown_kind};
pub use value::{ValueProblem, check_value, is_bare};
pub use write::sql;
