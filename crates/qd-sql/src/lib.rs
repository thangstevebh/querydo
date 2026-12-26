//! Splits SQL text into statements by dialect, using a tokenizer rather than a parser: half-written
//! SQL still splits, and nothing here ever fails. Also quotes names and string literals, reads what
//! a suggestion at the cursor should offer, and formats. Classifies a statement for read-only
//! connections, dangerous statements and transactions, reads the shape of a query, and writes the
//! `UPDATE` of an edited row, the `INSERT`s of an import and the `SELECT` of table data, whose
//! WHERE and ORDER BY text it checks, the WHERE of a foreign key, the `INSERT`s of an export, and
//! the statements of a copy of tables. Reads the name a `-- name:` line gives a statement, and the
//! statement without the comments before it, and writes the statement of a Visual Query canvas
//! ([`visual`]). Words the statements that open, guard and undo a transaction, and compares values
//! as each server writes them.
//!
//! Offsets are byte offsets into the text given.

mod cell;
mod complete;
mod condition;
mod copy;
mod dump;
mod edit;
mod format;
mod insert;
mod inspect;
mod keywords;
mod name;
mod quote;
mod rank;
mod safety;
mod shape;
mod split;
mod table;
mod token;
mod transaction;
pub mod visual;

pub use cell::{cell_value, is_binary_type, is_mixed_type, new_value};
pub use complete::{Completion, Context, RelationRef, completion_context};
pub use condition::{Comparison, TextOp, ValueOp, condition};
pub use copy::{
    ValueInserts, advance_sequence, advance_sequences, copy_select, copy_settings, identity_writes,
    rows_in,
};
pub use dump::{dump_head, identity_insert, move_sequence, push_dump_value};
pub use edit::{
    CellChange, CellSet, CellValue, DELETE_GROUP, Delete, EditTable, KeyValue, LAST_INSERT_ID,
    NewRowKey, OutputKey, RowEdit, auto_word, delete_rows, delete_statement, hides_default_key,
    insert_row, is_float_type, match_filter, mysql_float_text, new_row_key, read_rows,
    replaces_null_key, reread_statement, sqlserver_insert_read, update_statement, value_literal,
};
pub use format::{FormatOptions, Formatted, Kept, format, format_with};
pub use insert::{
    INSERT_BYTES, INSERT_ROWS, Insert, InsertTarget, SQLSERVER_INSERT_VALUES, insert_statements,
    rows_per_insert,
};
pub use inspect::{
    changes_schema, changes_session_view, contains_password, leading_words, names_password,
};
pub use keywords::{
    Dialect, Offered, Phrase, Place, is_keyword, is_reserved, keywords, offered, reserved,
};
pub use name::{statement_body, statement_name};
pub use quote::{
    QuoteReason, name_example, parse_name, quote_identifier, quote_literal, quote_reason,
    same_name, unquoted_name,
};
pub use rank::{Candidate, CandidateKind, RANK_LIMIT, rank};
pub use safety::{Class, Danger, ReadCheck, TxEffect, classify, only_plain_reads, statement_count};
pub use shape::{FalseOrigin, SelectShape, false_origin, select_shape};
pub use split::{Statement, repeated_batch, split, statement_at};
pub use table::{TableQuery, TableSelect, add_condition, add_order, order_text, table_select};
pub use token::{Token, TokenKind, tokenize};
pub use transaction::{
    ReadGuard, Savepoint, begin, begin_before, begin_by_hand, begin_to_write, manual_commit,
    read_guard, savepoint,
};
