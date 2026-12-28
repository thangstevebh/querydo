//! Export of one result to a file: the Export Result dialog, where the rows come from, and the sink
//! that counts them. SQL INSERT is its fifth format. A large export runs on a connection of its own
//! and says the bytes written. The files may be compressed or split. The points and the documents
//! of a collection have no SQL INSERT; points have their vectors when asked.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::v_flex;
use gpui_kit::*;
use qd_core::{Column, ColumnInfo, DbKind, FileTools, Row, Value};
use qd_engine::{RowSink, Written};
pub use qd_export::file_size;
use qd_export::{CsvOptions, InsertOptions, JsonLayout, KeepsNumbers, RowFormat, TsvOptions};
use qd_sql::{TokenKind, quote_identifier};
use qd_store::{ExportChoices, ExportFormat};
use rust_i18n::t;

use crate::dialog::{self, Confirm, Dismiss};
use crate::export_form::{
    Field, Form, Problem, WithForm, file_options, first_two, note, problem_of,
};
use crate::result::count;
use crate::theme::{color, tokens};
use crate::ui::Tone;
use crate::ui::button::Look;
use crate::ui::toggle::Checkbox;
use crate::ui::{self, Size};

/// Where the rows of the file come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// Every row is loaded: written from memory.
    Memory {
        rows: usize,
    },
    /// The server has more: the statement runs again, where `via` says.
    Again {
        loaded: usize,
        connection: String,
        via: Via,
    },
    /// Only the rows loaded.
    Loaded {
        rows: usize,
        why: OnlyLoaded,
    },
    /// The rows picked, from memory.
    Picked {
        rows: usize,
    },
    Points(PointsSource),
    Documents(DocumentsSource),
}

/// Where the points of a collection come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointsSource {
    /// Those of the list: from memory, or read again when there are `more` or with vectors.
    List {
        loaded: usize,
        more: bool,
        filtered: bool,
    },
    /// Only those loaded: the connection to the others was deleted.
    Deleted {
        points: usize,
    },
    /// Points similar to one, as they show.
    Similar {
        points: usize,
    },
    Picked {
        points: usize,
    },
}

impl PointsSource {
    pub fn reads_again(self, vectors: bool) -> bool {
        matches!(self, Self::List { more, .. } if more || vectors)
    }

    fn sentence(self, vectors: bool) -> String {
        let one = |points: usize, one: &'static str, many: &'static str| -> String {
            match points {
                1 => t!(one).into(),
                points => t!(many, points = count(points)).into(),
            }
        };
        match self {
            Self::List {
                loaded,
                more,
                filtered,
            } if more || vectors => {
                let loaded = match more {
                    true => one(loaded, "export_points.loaded_one", "export_points.loaded"),
                    false => t!("export_points.without_vectors").into(),
                };
                let again = match filtered {
                    true => t!("export_points.again_filter"),
                    false => t!("export_points.again"),
                };
                format!("{loaded} {again}")
            }
            Self::List { loaded, .. } => {
                one(loaded, "export_points.memory_one", "export_points.memory")
            }
            Self::Deleted { points } => {
                one(points, "export_points.deleted_one", "export_points.deleted")
            }
            Self::Similar { points } => {
                one(points, "export_points.similar_one", "export_points.similar")
            }
            Self::Picked { points } => t!("export_points.selection", points = count(points)).into(),
        }
    }

    /// Why the file cannot have the vectors.
    fn no_vectors(self) -> Option<SharedString> {
        match self {
            Self::List { .. } => None,
            Self::Deleted { .. } => Some(t!("export_points.vectors_deleted").into()),
            Self::Similar { .. } => Some(t!("export_points.vectors_similar").into()),
            Self::Picked { .. } => Some(t!("export_points.vectors_selection").into()),
        }
    }
}

/// Where the documents of a collection come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentsSource {
    /// Those of a read: from memory, or read again when there are `more`.
    Read {
        loaded: usize,
        more: bool,
        of: DocumentsOf,
    },
    /// Only those loaded: the connection to the others was deleted.
    Deleted {
        documents: usize,
    },
    /// Only those loaded: the server has no others any more.
    Gone {
        documents: usize,
    },
    Picked {
        documents: usize,
    },
    /// Every one of a collection picked in the tree, none of them loaded.
    Collection,
}

/// What a read of documents asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentsOf {
    Collection,
    Filter,
    /// What the stages make. `after`: they ran up to one of them only.
    Pipeline {
        after: Option<AfterStage>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AfterStage {
    /// Counted from 1.
    pub stage: usize,
    pub of: usize,
    pub name: String,
}

impl DocumentsSource {
    pub fn reads_again(&self) -> bool {
        matches!(self, Self::Read { more: true, .. } | Self::Collection)
    }

    fn sentence(&self) -> String {
        let one = |documents: usize, one: &'static str, many: &'static str| -> String {
            match documents {
                1 => t!(one).into(),
                documents => t!(many, documents = count(documents)).into(),
            }
        };
        match self {
            Self::Read { loaded, more, of } => {
                let piped = matches!(of, DocumentsOf::Pipeline { .. });
                let mut said = vec![match (more, piped) {
                    (true, _) => one(
                        *loaded,
                        "export_documents.loaded_one",
                        "export_documents.loaded",
                    ),
                    (false, false) => one(
                        *loaded,
                        "export_documents.memory_one",
                        "export_documents.memory",
                    ),
                    (false, true) => one(
                        *loaded,
                        "export_documents.piped_memory_one",
                        "export_documents.piped_memory",
                    ),
                }];
                if *more {
                    said.push(match of {
                        DocumentsOf::Collection => t!("export_documents.again").into(),
                        DocumentsOf::Filter => t!("export_documents.again_filter").into(),
                        DocumentsOf::Pipeline { .. } => {
                            t!("export_documents.again_pipeline").into()
                        }
                    });
                }
                if let DocumentsOf::Pipeline { after: Some(after) } = of {
                    said.push(
                        t!(
                            "export_documents.after",
                            stage = after.stage,
                            of = after.of,
                            name = after.name
                        )
                        .into(),
                    );
                }
                said.join(" ")
            }
            Self::Deleted { documents } => one(
                *documents,
                "export_documents.deleted_one",
                "export_documents.deleted",
            ),
            Self::Gone { documents } => one(
                *documents,
                "export_documents.gone_one",
                "export_documents.gone",
            ),
            Self::Picked { documents } => {
                t!("export_documents.selection", documents = count(*documents)).into()
            }
            Self::Collection => t!("export_documents.whole").into(),
        }
    }

    /// What the file of `format` has of a document.
    fn format_hint(&self, format: ExportFormat, tools: Option<FileTools>) -> Option<SharedString> {
        Some(match (format, self) {
            (ExportFormat::Json | ExportFormat::JsonLines, _) => {
                let tools = tools?;
                t!(
                    "export_documents.whole_documents",
                    writes = tools.writes,
                    reads = tools.reads
                )
                .into()
            }
            (_, Self::Collection) => t!("export_documents.first_columns").into(),
            _ => t!("export_documents.shown_columns").into(),
        })
    }
}

/// Where Export… runs a statement again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// A new connection to the same saved connection: the tab keeps running statements.
    NewConnection,
    /// The tab's session, inside its open transaction.
    Transaction,
    /// The tab's session: it ran more than plain reads, which a new session would not carry.
    Session,
    /// The tab's session: SQLite in memory, where a new connection is an empty database.
    Memory,
}

impl Via {
    pub fn on_tab_session(self) -> bool {
        self != Self::NewConnection
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnlyLoaded {
    /// The statement changes data: it does not run again.
    Changes,
    /// The session that read the result is gone, and another server or session would give
    /// other rows.
    SessionGone,
}

impl Source {
    pub fn runs_again(&self) -> bool {
        matches!(self, Self::Again { .. })
    }

    /// With the names to bold between `**`.
    pub fn sentence(&self) -> String {
        match self {
            Self::Memory { rows: 1 } => t!("export.memory_one").into(),
            Self::Memory { rows } => t!("export.memory", rows = count(*rows)).into(),
            Self::Picked { rows } => t!("export.selection", rows = count(*rows)).into(),
            Self::Again {
                loaded,
                connection,
                via,
            } => {
                let loaded = match loaded {
                    1 => t!("export.loaded_one"),
                    rows => t!("export.loaded", rows = count(*rows)),
                };
                let again = match via {
                    Via::NewConnection => t!("export.again", connection = connection),
                    Via::Transaction => t!("export.again_transaction", connection = connection),
                    Via::Session => t!("export.again_session"),
                    Via::Memory => t!("export.again_memory"),
                };
                format!("{loaded} {again}")
            }
            Self::Loaded { rows, why } => {
                let why = match why {
                    OnlyLoaded::Changes => t!("export.changes"),
                    OnlyLoaded::SessionGone => t!("export.session_gone"),
                };
                let writes = match rows {
                    1 => t!("export.writes_loaded_one"),
                    rows => t!("export.writes_loaded", rows = count(*rows)),
                };
                format!("{why} {writes}")
            }
            Self::Points(points) => points.sentence(false),
            Self::Documents(documents) => documents.sentence(),
        }
    }

    pub fn tone(&self) -> Tone {
        match self {
            Self::Loaded { .. }
            | Self::Points(PointsSource::Deleted { .. })
            | Self::Documents(DocumentsSource::Deleted { .. } | DocumentsSource::Gone { .. }) => {
                Tone::Warn
            }
            _ => Tone::Info,
        }
    }
}

/// What the dialog says of the rows the file will have: under its title, where they come from,
/// those with cells not saved, and the rows added it leaves out.
pub struct FileRows {
    /// `Query 3 on **orders-staging**`.
    pub subtitle: String,
    pub source: Source,
    pub unsaved_rows: usize,
    pub skipped: Skipped,
    /// A MySQL `FLOAT` goes out in 6 digits: Exact FLOAT values is off.
    pub short_floats: bool,
}

/// Rows added in the grid that a file from memory leaves out: it has what the database has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Skipped {
    /// Not saved.
    pub new: usize,
    /// Saved and not read back: the app does not know what the server stored.
    pub unread: usize,
}

/// The line of the dialog for rows with cells not saved.
pub fn unsaved_sentence(rows: usize) -> String {
    match rows {
        1 => t!("export.unsaved_one").into(),
        rows => t!("export.unsaved", rows = count(rows)).into(),
    }
}

/// The line of the dialog for the rows added it leaves out; none when there are none.
pub fn skipped_sentence(skipped: Skipped) -> Option<String> {
    let new: Option<String> = match skipped.new {
        0 => None,
        1 => Some(t!("export.skipped_new_one").into()),
        rows => Some(t!("export.skipped_new", rows = count(rows)).into()),
    };
    let unread: Option<String> = match skipped.unread {
        0 => None,
        1 => Some(t!("export.skipped_unread_one").into()),
        rows => Some(t!("export.skipped_unread", rows = count(rows)).into()),
    };
    match (new, unread) {
        (Some(new), Some(unread)) => Some(format!("{new} {unread}")),
        (new, unread) => new.or(unread),
    }
}

pub fn extension(format: ExportFormat) -> &'static str {
    match format {
        ExportFormat::Csv => "csv",
        ExportFormat::Tsv => "tsv",
        ExportFormat::Json => "json",
        ExportFormat::JsonLines => "jsonl",
        ExportFormat::Insert => "sql",
    }
}

/// `orders.csv` for a result of table `orders`, else `Query 3.csv`. A file tab's name loses its
/// `.sql`; characters macOS keeps out of file names go.
pub fn file_name(table: Option<&str>, tab_title: &str, format: ExportFormat) -> String {
    let base = table.filter(|table| !table.is_empty()).unwrap_or_else(|| {
        tab_title
            .strip_suffix(".sql")
            .filter(|stem| !stem.is_empty())
            .unwrap_or(tab_title)
    });
    let base: String = base
        .chars()
        .map(|c| if matches!(c, '/' | ':') { '-' } else { c })
        .collect();
    let base = base.trim_start_matches('.');
    let base = if base.trim().is_empty() {
        "export"
    } else {
        base
    };
    format!("{base}.{}", extension(format))
}

/// What SQL INSERT knows of a result.
#[derive(Clone, Debug, PartialEq)]
pub struct InsertFor {
    pub kind: DbKind,
    /// The table of the result, when it comes from one: Data, an editable result.
    pub table: Option<InsertTable>,
    pub columns: Vec<Column>,
    /// The table's name for each column of the result; empty when they are the result's.
    pub names: Vec<String>,
}

/// The table the statements insert into, as the dialog reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InsertTable {
    /// `None`: the connection's default schema or database.
    pub schema: Option<String>,
    pub table: String,
}

impl InsertTable {
    /// `public.orders`, quoted only where the name needs it.
    pub fn shown(&self, kind: DbKind) -> String {
        let table = quote_identifier(&self.table, kind);
        match &self.schema {
            Some(schema) => format!("{}.{table}", quote_identifier(schema, kind)),
            None => table.into_owned(),
        }
    }

    /// `TABLE` or `SCHEMA.TABLE` as typed, names quoted as the database quotes them.
    pub fn parse(text: &str, kind: DbKind) -> Option<Self> {
        let mut parts = Vec::new();
        let mut dot = true;
        for token in qd_sql::tokenize(text.trim(), kind) {
            let word = &text.trim()[token.range.clone()];
            match token.kind {
                TokenKind::Whitespace => {}
                kind if kind.is_trivia() => return None,
                TokenKind::Word | TokenKind::QuotedIdentifier if dot => {
                    let name = if token.kind == TokenKind::Word {
                        qd_sql::unquoted_name(word, kind).into_owned()
                    } else {
                        crate::table_data::unquote(word)
                    };
                    parts.push(name);
                    dot = false;
                }
                TokenKind::Other if word == "." && !dot => dot = true,
                _ => return None,
            }
        }
        if dot || parts.is_empty() || parts.len() > 2 || parts.iter().any(String::is_empty) {
            return None;
        }
        let table = parts.pop()?;
        Some(Self {
            schema: parts.pop(),
            table,
        })
    }

    /// The same table, a name without a schema meaning the result's.
    fn names(&self, other: &InsertTable, kind: DbKind) -> bool {
        qd_sql::same_name(&self.table, &other.table, kind)
            && match (&self.schema, &other.schema) {
                (Some(a), Some(b)) => qd_sql::same_name(a, b, kind),
                _ => true,
            }
    }
}

/// The options of [`InsertSink`] for `table`, with its columns when they are known.
pub fn insert_options(
    insert: &InsertFor,
    table: &InsertTable,
    table_columns: Option<&[ColumnInfo]>,
    one_row: bool,
    heading: Option<String>,
) -> InsertOptions {
    let known = insert
        .table
        .as_ref()
        .is_some_and(|known| known.names(table, insert.kind));
    InsertOptions {
        table_columns: table_columns.filter(|_| known).map(<[ColumnInfo]>::to_vec),
        names: if known {
            insert.names.clone()
        } else {
            Vec::new()
        },
        rows: one_row.then_some(NonZeroUsize::MIN),
        heading,
        ..InsertOptions::new(insert.kind, table.schema.clone(), table.table.clone())
    }
}

/// What the dialog says the file does with the table's columns: those left out, and those whose
/// numbers it keeps. `None` while the table's columns are not read.
pub fn insert_sentence(
    insert: &InsertFor,
    options: &InsertOptions,
) -> Option<Result<String, String>> {
    if insert.table.is_none() {
        return Some(Ok(t!("export.not_one_table").into()));
    }
    options.table_columns.as_ref()?;
    let plan = match options.plan(&insert.columns) {
        Ok(plan) => plan,
        Err(error) => return Some(Err(error.to_string())),
    };
    let mut sentences: Vec<String> = Vec::new();
    match plan.computed.as_slice() {
        [] => {}
        [name] => sentences.push(t!("export.computed_one", name = name).into()),
        names => {
            let names: Vec<String> = names.iter().map(|name| format!("**{name}**")).collect();
            sentences.push(t!("export.computed", names = names.join(", ")).into());
        }
    }
    for column in &plan.columns {
        let name = &column.name;
        let Some(auto) = column.auto else {
            continue;
        };
        let sentence = match KeepsNumbers::of(auto, insert.kind) {
            KeepsNumbers::Overrides => t!("export.keeps_overriding", name = name),
            KeepsNumbers::MovesSequence => t!("export.keeps_sequence", name = name),
            KeepsNumbers::IdentityInsert => t!("export.keeps_identity_insert", name = name),
            KeepsNumbers::Plain => t!("export.keeps", name = name),
        };
        sentences.push(sentence.into());
    }
    Some(Ok(sentences.join(" ")))
}

/// The format of the file, as `qd` writes it. SQL INSERT takes `insert`.
pub fn row_format(choices: &ExportChoices, insert: Option<InsertOptions>) -> io::Result<RowFormat> {
    Ok(match choices.format {
        ExportFormat::Csv => RowFormat::Csv(csv_options(choices)?),
        ExportFormat::Tsv => RowFormat::Tsv(TsvOptions {
            header: choices.header,
            null: choices.tsv_null.clone(),
        }),
        ExportFormat::Json => RowFormat::Json(JsonLayout::Array),
        ExportFormat::JsonLines => RowFormat::Json(JsonLayout::Lines),
        ExportFormat::Insert => RowFormat::Insert(Box::new(insert.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "no table for the INSERT statements",
            )
        })?)),
    })
}

fn csv_options(choices: &ExportChoices) -> io::Result<CsvOptions> {
    let delimiter = u8::try_from(choices.delimiter)
        .ok()
        .filter(u8::is_ascii)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not an ASCII delimiter"))?;
    Ok(CsvOptions {
        delimiter,
        header: choices.header,
        null: choices.csv_null.clone(),
        bom: choices.bom,
    })
}

/// What the tab and the export thread share while the file is written.
#[derive(Default)]
pub struct Shared {
    pub written: AtomicU64,
    /// The bytes and files that reached the disk.
    pub disk: Arc<Written>,
    pub stop: AtomicBool,
}

/// The files exports are writing now, across windows: a second export to one of them does not
/// start, as two would each write their own temporary file and the last to end would win.
static WRITING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// `path` is being written until this drops.
pub struct Claim(PathBuf);

impl Claim {
    /// `None` while another export writes `path`. For an export that splits, `path` is its first
    /// file: one that has it has the numbers after it.
    pub fn take(path: &Path) -> Option<Self> {
        let mut writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        writing
            .insert(path.to_owned())
            .then(|| Self(path.to_owned()))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        WRITING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

/// The disk the file is on has no room left.
pub fn disk_full(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::StorageFull
}

/// Counts the rows written, stops at Cancel, and writes over the rows read the values the server
/// stored at a save. Of the rows loaded, it leaves out those a save deleted and writes after them
/// the rows saves added.
pub struct Counted {
    inner: Box<dyn RowSink>,
    shared: Arc<Shared>,
    stored: HashMap<usize, Vec<(usize, Value)>>,
    next: usize,
    gone: HashSet<usize>,
    added: Vec<Row>,
}

impl Counted {
    pub fn new(
        inner: Box<dyn RowSink>,
        shared: Arc<Shared>,
        stored: HashMap<usize, Vec<(usize, Value)>>,
    ) -> Self {
        Self {
            inner,
            shared,
            stored,
            next: 0,
            gone: HashSet::new(),
            added: Vec::new(),
        }
    }

    /// The rows loaded a save deleted, and the rows saves added, for a file of the rows loaded.
    pub fn saved(mut self, gone: HashSet<usize>, added: Vec<Row>) -> Self {
        self.gone = gone;
        self.added = added;
        self
    }

    fn write(&mut self, rows: &[Row]) -> io::Result<()> {
        self.inner.rows(rows)?;
        self.shared
            .written
            .fetch_add(rows.len() as u64, Ordering::Relaxed);
        Ok(())
    }
}

impl RowSink for Counted {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        self.inner.begin(columns)
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        if self.shared.stop.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let first = self.next;
        self.next += rows.len();
        let range = first..self.next;
        let stored = self.stored.keys().any(|row| range.contains(row));
        let gone = self.gone.iter().any(|row| range.contains(row));
        if !stored && !gone {
            return self.write(rows);
        }
        let mut batch = rows.to_vec();
        for (row, cells) in &self.stored {
            if let Some(values) = range
                .contains(row)
                .then(|| batch.get_mut(row - first))
                .flatten()
            {
                for (col, value) in cells {
                    if let Some(slot) = values.get_mut(*col) {
                        *slot = value.clone();
                    }
                }
            }
        }
        if gone {
            let mut at = first;
            batch.retain(|_| {
                at += 1;
                !self.gone.contains(&(at - 1))
            });
        }
        self.write(&batch)
    }

    fn finish(&mut self) -> io::Result<()> {
        if !self.added.is_empty() {
            let added = std::mem::take(&mut self.added);
            self.write(&added)?;
        }
        self.inner.finish()
    }
}

/// An `io::Error` as the app says it: `No space left on device`, without `(os error 28)`.
pub fn io_text(error: &io::Error) -> String {
    let text = error.to_string();
    match text.rfind(" (os error ") {
        Some(at) if text.ends_with(')') => text[..at].to_owned(),
        _ => text,
    }
}

/// The first line of a file of SQL INSERT: the table, where it is from and when.
pub fn heading(table: &str, connection: &str) -> String {
    format!(
        "{table} from {connection}, written by querydo at {}",
        chrono::Local::now().format("%Y-%m-%d %H:%M")
    )
}

pub fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Names shown before the rest is only counted.
const NAMES_SHOWN: usize = 3;

/// `customers.csv, orders.csv`; past three, `a.csv, b.csv, c.csv and 4 more`.
pub fn some_names(names: &[String]) -> String {
    let shown = names[..names.len().min(NAMES_SHOWN)].join(", ");
    match names.len() - names.len().min(NAMES_SHOWN) {
        0 => shown,
        more => t!("export.and_more", names = shown, count = count(more)).into(),
    }
}

/// `orders-004.csv and orders-005.csv`; past three as [`some_names`].
pub fn all_names(names: &[String]) -> String {
    match names {
        [first @ .., last] if !first.is_empty() && names.len() <= NAMES_SHOWN => {
            t!("export.and", names = first.join(", "), last = last).into()
        }
        _ => some_names(names),
    }
}

pub fn display_names(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().map(|path| display_name(path)).collect()
}

/// `orders.csv`, or `3 files, orders-001.csv to orders-003.csv,` in the line of a finished
/// export.
pub fn to_files(files: &[PathBuf]) -> String {
    match files {
        [] => String::new(),
        [file] => display_name(file),
        [first, .., last] => t!(
            "export.to_files",
            count = count(files.len()),
            first = display_name(first),
            last = display_name(last)
        )
        .into(),
    }
}

/// The numbered files of an earlier export still in the folder, which this one did not replace.
pub fn left_sentence(left: &[PathBuf]) -> Option<String> {
    let names = display_names(left);
    match names.as_slice() {
        [] => None,
        [name] => Some(t!("export.left_one", name = name).into()),
        names => Some(t!("export.left", names = all_names(names)).into()),
    }
}

pub enum ExportEvent {
    /// With the table of SQL INSERT.
    Export(ExportChoices, Option<InsertTable>),
    Closed,
}

/// The Export dialog of a result.
pub struct ExportDialog {
    form: Form,
    tab_title: SharedString,
    rows: FileRows,
    /// None for a collection, which makes no INSERT.
    insert: Option<InsertFor>,
    /// Of a collection of points only.
    points: Option<PointsFile>,
    /// What reads a file of JSON back, for the documents of a collection.
    tools: Option<FileTools>,
    table: Entity<InputState>,
    /// The columns of the result's table, once read: what the file leaves out.
    table_columns: Option<Vec<ColumnInfo>>,
    /// Export Selection… offers what Export… writes in place of the rows picked.
    every: Option<FileRows>,
    every_on: bool,
    fields: ScrollHandle,
    focus: FocusHandle,
    _subscription: Subscription,
}

/// Where the words of a [`Checkbox`] start, for a hint under them.
const CHECKBOX_TEXT: f32 = 21.;

/// What the dialog of a collection has more than a result's.
pub struct PointsFile {
    /// The box: off each time the dialog opens, as the file grows many times.
    vectors: bool,
    /// Why no file of the collection has vectors.
    no_vectors: Option<SharedString>,
    /// The points the sort leaves out, once counted.
    left_out: Option<String>,
}

impl PointsFile {
    pub fn new(no_vectors: Option<SharedString>, left_out: Option<String>) -> Self {
        Self {
            vectors: false,
            no_vectors,
            left_out,
        }
    }
}

impl EventEmitter<ExportEvent> for ExportDialog {}

impl WithForm for ExportDialog {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }
}

impl ExportDialog {
    pub fn new(
        choices: ExportChoices,
        tab_title: SharedString,
        rows: FileRows,
        insert: InsertFor,
        every: Option<FileRows>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::of(choices, tab_title, rows, Some(insert), every, window, cx)
    }

    /// Of the points of a collection.
    pub fn of_points(
        choices: ExportChoices,
        collection: SharedString,
        rows: FileRows,
        points: PointsFile,
        every: Option<FileRows>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            points: Some(points),
            ..Self::of(choices, collection, rows, None, every, window, cx)
        }
    }

    /// Of the documents of a collection. `tools`: those of its database for a file of JSON.
    pub fn of_documents(
        choices: ExportChoices,
        collection: SharedString,
        rows: FileRows,
        tools: Option<FileTools>,
        every: Option<FileRows>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            tools,
            ..Self::of(choices, collection, rows, None, every, window, cx)
        }
    }

    fn of(
        mut choices: ExportChoices,
        tab_title: SharedString,
        rows: FileRows,
        insert: Option<InsertFor>,
        every: Option<FileRows>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if insert.is_none() && choices.format == ExportFormat::Insert {
            choices.format = ExportFormat::Csv;
        }
        let shown = insert
            .as_ref()
            .and_then(|insert| Some(insert.table.as_ref()?.shown(insert.kind)))
            .unwrap_or_default();
        let table = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("export.table_placeholder"))
                .default_value(shown)
        });
        let subscription = cx.subscribe(&table, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let form = Form::new(&choices, window, cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            form,
            tab_title,
            rows,
            insert,
            points: None,
            tools: None,
            table,
            table_columns: None,
            every,
            every_on: false,
            fields: ScrollHandle::new(),
            focus,
            _subscription: subscription,
        }
    }

    /// The columns of the result's table arrived.
    pub fn set_table_columns(&mut self, columns: Vec<ColumnInfo>, cx: &mut Context<Self>) {
        self.table_columns = Some(columns);
        cx.notify();
    }

    pub fn insert(&self) -> Option<&InsertFor> {
        self.insert.as_ref()
    }

    pub fn table_columns(&self) -> Option<&[ColumnInfo]> {
        self.table_columns.as_deref()
    }

    /// Export Selection… with its box on: the file has what Export… writes.
    pub fn every_row(&self) -> bool {
        self.every_on && self.every.is_some()
    }

    /// The points the sort leaves out are counted beside the read, and may come late.
    pub fn set_left_out(&mut self, left_out: Option<String>, cx: &mut Context<Self>) {
        if let Some(points) = &mut self.points
            && points.left_out != left_out
        {
            points.left_out = left_out;
            cx.notify();
        }
    }

    /// The file gets the vectors: the box is on, and the points it is about can have them.
    pub fn with_vectors(&self) -> bool {
        self.points.as_ref().is_some_and(|points| points.vectors) && self.no_vectors().is_none()
    }

    fn no_vectors(&self) -> Option<SharedString> {
        let Source::Points(source) = &self.file_rows().source else {
            return None;
        };
        let whole = self.points.as_ref();
        whole
            .and_then(|points| points.no_vectors.clone())
            .or_else(|| source.no_vectors())
    }

    /// Vectors, with what it does under it, or why it is off.
    fn vectors_box(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let points = self.points.as_ref()?;
        let off = self.no_vectors();
        let vectors = Checkbox::new(
            "export-vectors",
            t!("export_points.vectors"),
            points.vectors && off.is_none(),
            dialog::background(cx),
            ui::listen(cx, |this: &mut Self, _, cx| {
                if let Some(points) = &mut this.points {
                    points.vectors ^= true;
                }
                cx.notify();
            }),
        )
        .disabled(off.is_some());
        let hint = off.unwrap_or_else(|| t!("export_points.vectors_hint").into());
        Some(
            v_flex()
                .items_start()
                .child(vectors)
                .child(div().pl(px(CHECKBOX_TEXT)).child(note(
                    "export-vectors-hint",
                    hint,
                    tokens(cx).fg2,
                )))
                .into_any_element(),
        )
    }

    fn file_rows(&self) -> &FileRows {
        self.every
            .as_ref()
            .filter(|_| self.every_on)
            .unwrap_or(&self.rows)
    }

    /// The table typed for SQL INSERT, or why it cannot be used.
    fn insert_table(&self, cx: &App) -> Result<InsertTable, Problem> {
        let text = self.table.read(cx).value().to_string();
        let needed = || (Field::Table, t!("export.table_needed").into());
        let kind = self.insert.as_ref().ok_or_else(needed)?.kind;
        if text.trim().is_empty() {
            return Err(needed());
        }
        InsertTable::parse(&text, kind).ok_or_else(|| {
            let example = quote_identifier("my table", kind).into_owned();
            (
                Field::Table,
                t!("export.table_bad", example = example).into(),
            )
        })
    }

    /// What the dialog says of the columns, once the table's are read; an error when no INSERT
    /// can be written.
    fn insert_sentence(&self, cx: &App) -> Option<Result<String, String>> {
        let insert = self.insert.as_ref()?;
        if insert.table.is_none() {
            return Some(Ok(t!("export.not_one_table").into()));
        }
        let table = self.insert_table(cx).ok()?;
        let options = insert_options(
            insert,
            &table,
            self.table_columns.as_deref(),
            self.form.one_row,
            None,
        );
        insert_sentence(insert, &options)
    }

    /// The name the save panel suggests: the table SQL INSERT writes into, the table of Data or of
    /// an editable result, else the tab's. `.gz` comes after it, and the numbers of a split go into
    /// it.
    pub fn file_name(&self, cx: &App) -> String {
        let typed = (self.form.format == ExportFormat::Insert)
            .then(|| self.insert_table(cx).ok())
            .flatten();
        let known = self
            .insert
            .as_ref()
            .and_then(|insert| insert.table.as_ref());
        let table = typed.as_ref().or(known).map(|table| table.table.as_str());
        // The name of a collection may end with `.sql`.
        let collection = self.insert.is_none().then_some(self.tab_title.as_ref());
        file_name(table.or(collection), &self.tab_title, self.form.format)
    }

    /// What the files are called.
    fn files_hint(&self, choices: &ExportChoices, cx: &App) -> Option<SharedString> {
        let options = file_options(choices);
        let name = self.file_name(cx);
        if options.split_rows.is_some() {
            let [first, second] = first_two(&name, options);
            return Some(t!("export.writes_split", first = first, second = second).into());
        }
        options.gzip.then(|| {
            let file = display_name(&options.path(Path::new(&name)));
            t!("export.writes", file = file).into()
        })
    }

    fn choices(&self, cx: &App) -> Result<ExportChoices, Problem> {
        let choices = self.form.choices(cx)?;
        if choices.format == ExportFormat::Insert {
            self.insert_table(cx)?;
            if let Some(Err(error)) = self.insert_sentence(cx) {
                return Err((Field::Columns, error.into()));
            }
        }
        Ok(choices)
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        if let Ok(choices) = self.choices(cx) {
            let table = (choices.format == ExportFormat::Insert)
                .then(|| self.insert_table(cx).ok())
                .flatten();
            cx.emit(ExportEvent::Export(choices, table));
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(ExportEvent::Closed);
    }
}

impl Render for ExportDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let (problem, hint) = match self.choices(cx) {
            Ok(choices) => (None, self.files_hint(&choices, cx)),
            Err(problem) => (Some(problem), None),
        };
        let problem = problem.as_ref();

        let mut body = dialog::body();
        let every = self.every.as_ref().and_then(|every| {
            let label = match (&self.rows.source, &every.source) {
                (Source::Picked { rows }, _) => t!("export.every_row", rows = count(*rows)),
                (Source::Points(PointsSource::Picked { points }), Source::Points(every)) => {
                    let points = count(*points);
                    match every {
                        PointsSource::Similar { .. } => {
                            t!("export_points.every_similar", points = points)
                        }
                        PointsSource::List { filtered: true, .. } => {
                            t!("export_points.every_filter", points = points)
                        }
                        _ => t!("export_points.every", points = points),
                    }
                }
                (
                    Source::Documents(DocumentsSource::Picked { documents }),
                    Source::Documents(every),
                ) => {
                    let documents = count(*documents);
                    let of = match every {
                        DocumentsSource::Read { of, .. } => of,
                        _ => &DocumentsOf::Collection,
                    };
                    match of {
                        DocumentsOf::Collection => {
                            t!("export_documents.every", documents = documents)
                        }
                        DocumentsOf::Filter => {
                            t!("export_documents.every_filter", documents = documents)
                        }
                        DocumentsOf::Pipeline { .. } => {
                            t!("export_documents.every_pipeline", documents = documents)
                        }
                    }
                }
                _ => return None,
            };
            let title = match self.rows.source {
                Source::Points(_) => t!("export_points.points"),
                Source::Documents(_) => t!("export_documents.documents"),
                _ => t!("export.rows"),
            };
            Some((title, label))
        });
        if let Some((title, label)) = every {
            let every = Checkbox::new(
                "export-every-row",
                label,
                self.every_on,
                dialog::background(cx),
                ui::listen(cx, |this: &mut Self, _, cx| {
                    this.every_on = !this.every_on;
                    cx.notify();
                }),
            );
            body = body.child(ui::field::field_24(title, every, cx));
        }
        let hint_of_format = match &self.file_rows().source {
            Source::Documents(documents) => documents.format_hint(self.form.format, self.tools),
            _ => None,
        };
        let format = self
            .form
            .format_field(self.insert.is_some(), hint_of_format, cx);
        body = body.child(format);
        let insert = self.form.format == ExportFormat::Insert;
        if insert {
            let table_problem = problem_of(problem, Field::Table);
            let mut table = ui::input::input(&self.table, "export-table", Size::Regular);
            if table_problem.is_some() {
                table = table.focus_bordered(false).border_color(color(tokens.err));
            }
            let under = match table_problem {
                Some(text) => note("export-table-problem", text, tokens.err),
                None => note(
                    "export-table-hint",
                    t!("export.table_hint").into(),
                    tokens.fg2,
                ),
            };
            body = body.child(ui::field::field(
                t!("export.table"),
                v_flex().child(div().w(px(260.)).child(table)).child(under),
                cx,
            ));
        }
        let vectors = self.vectors_box(cx);
        body = body
            .children(self.form.option_fields(problem, vectors, cx))
            .child(self.form.files_field(problem, hint, cx));
        if insert {
            match self.insert_sentence(cx) {
                Some(Ok(sentence)) if !sentence.is_empty() => {
                    body = body.child(ui::message::rich(
                        "export-columns",
                        Tone::Info,
                        None,
                        &sentence,
                        cx,
                    ));
                }
                Some(Err(_)) => {
                    if let Some(text) = problem_of(problem, Field::Columns) {
                        body = body.child(ui::message::rich(
                            "export-columns",
                            Tone::Err,
                            None,
                            &text,
                            cx,
                        ));
                    }
                }
                _ => {}
            }
        }
        let rows = self.file_rows();
        let subtitle = rows.subtitle.clone();
        let sentence = match &rows.source {
            Source::Points(points) => points.sentence(self.with_vectors()),
            source => source.sentence(),
        };
        body = body.child(ui::message::rich(
            "export-source",
            rows.source.tone(),
            None,
            &sentence,
            cx,
        ));
        if let (Some(points), Source::Points(PointsSource::List { .. })) =
            (&self.points, &rows.source)
            && let Some(left_out) = &points.left_out
        {
            body = body.child(ui::message::rich(
                "export-left-out",
                Tone::Warn,
                None,
                left_out,
                cx,
            ));
        }
        if rows.unsaved_rows > 0 {
            body = body.child(ui::message::rich(
                "export-unsaved",
                Tone::Warn,
                Some(IconName::Pencil),
                &unsaved_sentence(rows.unsaved_rows),
                cx,
            ));
        }
        if let Some(skipped) = skipped_sentence(rows.skipped) {
            body = body.child(ui::message::rich(
                "export-skipped",
                Tone::Warn,
                Some(IconName::Pencil),
                &skipped,
                cx,
            ));
        }
        if rows.short_floats {
            body = body.child(ui::message::rich(
                "export-short-floats",
                Tone::Warn,
                None,
                &t!("export.short_floats"),
                cx,
            ));
        }

        let footer = dialog::footer(cx)
            .child(div().flex_1())
            .child(
                ui::button::button("export-dismiss", None, t!("dialog.cancel"), Look::Plain, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            )
            .child(ui::button::off(
                ui::button::button(
                    "export-confirm",
                    None,
                    t!("export.export"),
                    Look::Primary,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.export(cx))),
                problem.is_some(),
            ));

        dialog::panel("export-dialog-panel", 580., cx)
            .max_h(dialog::max_height(window, cx))
            .key_context(dialog::CONTEXT)
            .on_action(cx.listener(|this, _: &Confirm, _, cx| this.export(cx)))
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.close(cx)))
            .test_support()
            .child(dialog::heading().child(match self.rows.source {
                Source::Documents(DocumentsSource::Collection) => t!("export_documents.title"),
                _ => t!("export.title"),
            }))
            .child(dialog::rich_explanation("export-subtitle", &subtitle, cx))
            .child(dialog::scrolling("export-fields", &self.fields, body))
            .child(footer)
            .focus_trap("export-dialog", &self.focus)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::io;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use qd_core::{AutoKind, Column, ColumnInfo, DbKind, FileTools, Generated, Row, Value};
    use qd_engine::RowSink;
    use qd_export::{CsvOptions, TsvOptions};
    use qd_store::{ExportChoices, ExportFormat};

    use super::{
        AfterStage, Claim, Counted, DocumentsOf, DocumentsSource, InsertFor, InsertTable,
        OnlyLoaded, PointsSource, Shared, Skipped, Source, Via, all_names, csv_options, disk_full,
        file_name, insert_options, insert_sentence, io_text, left_sentence, skipped_sentence,
        some_names, to_files, unsaved_sentence,
    };
    use crate::ui::Tone;

    struct Kept(Arc<std::sync::Mutex<Vec<Row>>>);

    impl RowSink for Kept {
        fn begin(&mut self, _: &[Column]) -> io::Result<()> {
            Ok(())
        }

        fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
            self.0.lock().unwrap().extend_from_slice(rows);
            Ok(())
        }

        fn finish(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn text(s: &str) -> Value {
        Value::Text(s.to_owned())
    }

    #[test]
    fn stored_values_go_over_the_rows_read_in_every_batch() {
        let kept = Arc::new(std::sync::Mutex::new(Vec::new()));
        let shared = Arc::new(Shared::default());
        let stored = HashMap::from([
            (1, vec![(1, text("saved"))]),
            (3, vec![(0, Value::Null), (1, text("too"))]),
            (9, vec![(0, text("past the end"))]),
        ]);
        let mut sink = Counted::new(Box::new(Kept(kept.clone())), shared.clone(), stored);
        let row = |a: &str, b: &str| vec![text(a), text(b)];
        sink.rows(&[row("a0", "b0"), row("a1", "b1")]).unwrap();
        sink.rows(&[row("a2", "b2"), row("a3", "b3"), row("a4", "b4")])
            .unwrap();
        assert_eq!(
            *kept.lock().unwrap(),
            [
                row("a0", "b0"),
                row("a1", "saved"),
                row("a2", "b2"),
                vec![Value::Null, text("too")],
                row("a4", "b4"),
            ]
        );
        assert_eq!(shared.written.load(Ordering::Relaxed), 5);
    }

    #[test]
    fn rows_deleted_stay_out_and_rows_added_come_last() {
        let kept = Arc::new(std::sync::Mutex::new(Vec::new()));
        let shared = Arc::new(Shared::default());
        let stored = HashMap::from([(2, vec![(0, text("saved"))])]);
        let mut sink = Counted::new(Box::new(Kept(kept.clone())), shared.clone(), stored)
            .saved(HashSet::from([1, 3]), vec![vec![text("new")]]);
        sink.rows(&[vec![text("a0")], vec![text("a1")]]).unwrap();
        sink.rows(&[vec![text("a2")], vec![text("a3")], vec![text("a4")]])
            .unwrap();
        sink.finish().unwrap();
        assert_eq!(
            *kept.lock().unwrap(),
            [
                vec![text("a0")],
                vec![text("saved")],
                vec![text("a4")],
                vec![text("new")]
            ]
        );
        assert_eq!(shared.written.load(Ordering::Relaxed), 4);
        assert_eq!(skipped_sentence(Skipped::default()), None);
        assert_eq!(
            skipped_sentence(Skipped { new: 2, unread: 0 }).as_deref(),
            Some("2 new rows are not saved, so the file leaves them out.")
        );
        assert_eq!(
            skipped_sentence(Skipped { new: 1, unread: 1 }).as_deref(),
            Some(
                "1 new row is not saved, so the file leaves it out. 1 row saved but not read \
                 back is left out: run the query again to export it."
            )
        );
    }

    #[test]
    fn the_dialog_says_where_the_documents_come_from() {
        let read = |loaded, more, of| DocumentsSource::Read { loaded, more, of };
        let piped = |after: Option<(usize, usize)>| DocumentsOf::Pipeline {
            after: after.map(|(stage, of)| AfterStage {
                stage,
                of,
                name: "$match".into(),
            }),
        };
        let read_again = "1 document is loaded, and the result has more.";
        for (source, again, said) in [
            (
                read(1, false, DocumentsOf::Filter),
                false,
                "1 document is loaded. querydo writes it from memory and does not read the \
                 collection again."
                    .to_owned(),
            ),
            (
                read(1, false, piped(None)),
                false,
                "1 document is loaded. querydo writes it from memory; the pipeline does not run \
                 again."
                    .to_owned(),
            ),
            (
                read(1, true, DocumentsOf::Collection),
                true,
                format!(
                    "{read_again} Export reads every document of the collection again and writes \
                     it to the file. Documents may differ from what you see."
                ),
            ),
            (
                read(1, true, piped(Some((2, 3)))),
                true,
                format!(
                    "{read_again} Export runs the pipeline again and writes every document it \
                     gives to the file. Documents may differ from what you see. The file has the \
                     documents after stage 2 of 3, $match."
                ),
            ),
            (
                DocumentsSource::Deleted { documents: 1 },
                false,
                "The connection was deleted, so querydo can't read the other documents. Export \
                 writes the 1 document loaded."
                    .to_owned(),
            ),
            (
                DocumentsSource::Gone { documents: 1_200 },
                false,
                "The collection is gone, so querydo can't read its other documents. Export writes \
                 the 1,200 documents loaded."
                    .to_owned(),
            ),
        ] {
            assert_eq!(source.reads_again(), again, "{source:?}");
            assert_eq!(source.sentence(), said);
        }
        assert!(DocumentsSource::Collection.reads_again());
        assert!(!DocumentsSource::Picked { documents: 2 }.reads_again());
        let deleted = Source::Documents(DocumentsSource::Deleted { documents: 1 });
        assert_eq!(deleted.tone(), Tone::Warn);
    }

    /// The tools of a database that has none named are not made up.
    #[test]
    fn the_format_says_what_the_file_has_of_a_document() {
        let tools = FileTools {
            writes: "dumps",
            reads: "loads",
        };
        let read = DocumentsSource::Picked { documents: 2 };
        let hint = |source: &DocumentsSource, format, tools| {
            source.format_hint(format, tools).map(String::from)
        };
        for format in [ExportFormat::Json, ExportFormat::JsonLines] {
            assert_eq!(
                hint(&read, format, Some(tools)).unwrap(),
                "Extended JSON, as dumps writes it. loads reads it back."
            );
            assert_eq!(hint(&read, format, None), None);
        }
        let shown = hint(&read, ExportFormat::Tsv, None).unwrap();
        assert!(shown.starts_with("The columns shown."), "{shown}");
        let first = hint(&DocumentsSource::Collection, ExportFormat::Csv, None).unwrap();
        assert!(first.starts_with("A column for each key"), "{first}");
    }

    #[test]
    fn points_say_where_they_come_from() {
        let list = |loaded, more, filtered| PointsSource::List {
            loaded,
            more,
            filtered,
        };
        let all = "Export reads every point of the collection again and writes it to the file. \
                   Points may differ from what you see.";
        for (source, vectors, again, text) in [
            (
                list(1204, false, true),
                false,
                false,
                "All 1,204 points are loaded. querydo writes them from memory and does not read \
                 the collection again."
                    .to_owned(),
            ),
            (
                list(1, false, false),
                false,
                false,
                "1 point is loaded. querydo writes it from memory and does not read the \
                 collection again."
                    .to_owned(),
            ),
            (
                list(1, true, false),
                false,
                true,
                format!("1 point is loaded, and the collection has more. {all}"),
            ),
            (
                list(200, true, false),
                true,
                true,
                format!("200 points are loaded, and the collection has more. {all}"),
            ),
            (
                list(3, false, false),
                true,
                true,
                format!("The points are loaded without their vectors. {all}"),
            ),
            (
                PointsSource::Similar { points: 1 },
                true,
                false,
                "querydo writes the 1 similar point from memory.".to_owned(),
            ),
            (
                PointsSource::Deleted { points: 1 },
                true,
                false,
                "The connection was deleted, so querydo can't read the other points. Export \
                 writes the 1 point loaded."
                    .to_owned(),
            ),
        ] {
            assert_eq!(source.sentence(vectors), text);
            assert_eq!(source.reads_again(vectors), again, "{source:?}");
        }
        assert_eq!(list(3, false, false).no_vectors(), None);
        assert!(PointsSource::Similar { points: 1 }.no_vectors().is_some());
        assert_eq!(
            Source::Points(PointsSource::Deleted { points: 1 }).tone(),
            Tone::Warn
        );
        assert_eq!(Source::Points(list(3, true, false)).tone(), Tone::Info);
    }

    #[test]
    fn a_stop_ends_the_next_batch() {
        let kept = Arc::new(std::sync::Mutex::new(Vec::new()));
        let shared = Arc::new(Shared::default());
        let mut sink = Counted::new(Box::new(Kept(kept.clone())), shared.clone(), HashMap::new());
        sink.rows(&[vec![text("a")]]).unwrap();
        shared.stop.store(true, Ordering::Relaxed);
        let error = sink.rows(&[vec![text("b")]]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(kept.lock().unwrap().len(), 1);
        assert_eq!(shared.written.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn file_names_follow_the_table_or_the_tab() {
        assert_eq!(
            file_name(Some("orders"), "Query 3", ExportFormat::Csv),
            "orders.csv"
        );
        assert_eq!(
            file_name(None, "Query 3", ExportFormat::Json),
            "Query 3.json"
        );
        assert_eq!(
            file_name(Some(""), "Query 3", ExportFormat::Tsv),
            "Query 3.tsv"
        );
        assert_eq!(
            file_name(None, "report.sql", ExportFormat::JsonLines),
            "report.jsonl"
        );
        assert_eq!(file_name(None, ".sql", ExportFormat::Csv), "sql.csv");
        assert_eq!(
            file_name(Some("a/b:c"), "Q", ExportFormat::Csv),
            "a-b-c.csv"
        );
        assert_eq!(
            file_name(Some(".hidden"), "Q", ExportFormat::Csv),
            "hidden.csv"
        );
        assert_eq!(file_name(Some("  "), "Q", ExportFormat::Csv), "export.csv");
    }

    #[test]
    fn os_errors_lose_their_number() {
        let full = io::Error::from_raw_os_error(28);
        assert_eq!(io_text(&full), "No space left on device");
        let plain = io::Error::other("cannot write");
        assert_eq!(io_text(&plain), "cannot write");
    }

    #[test]
    fn the_defaults_are_qd_defaults() {
        let choices = ExportChoices::default();
        assert_eq!(csv_options(&choices).unwrap(), CsvOptions::default());
        assert_eq!(
            TsvOptions {
                header: choices.header,
                null: choices.tsv_null.clone(),
            },
            TsvOptions::default()
        );
        let wide = ExportChoices {
            delimiter: 'é',
            ..choices
        };
        assert!(csv_options(&wide).is_err());
    }

    #[test]
    fn the_source_says_where_the_rows_come_from() {
        let memory = Source::Memory { rows: 1204 };
        assert_eq!(
            memory.sentence(),
            "All 1,204 rows are loaded. querydo writes them from memory; the query does not run again."
        );
        assert_eq!(
            Source::Memory { rows: 1 }.sentence(),
            "1 row is loaded. querydo writes it from memory; the query does not run again."
        );
        let again = Source::Again {
            loaded: 200,
            connection: "orders-staging".into(),
            via: Via::NewConnection,
        };
        assert_eq!(
            again.sentence(),
            "200 rows are loaded, and the result has more. Export runs the query again on a new \
             connection to **orders-staging** and writes every row to the file. You can keep \
             working in this tab. Rows may differ from what you see."
        );
        let inside = Source::Again {
            loaded: 1,
            connection: "orders-staging".into(),
            via: Via::Transaction,
        };
        assert_eq!(
            inside.sentence(),
            "1 row is loaded, and the result has more. Export runs the query again inside the open \
             transaction on **orders-staging**. Run waits until the export ends."
        );
        let session = Source::Again {
            loaded: 200,
            connection: "orders-staging".into(),
            via: Via::Session,
        };
        assert_eq!(
            session.sentence(),
            "200 rows are loaded, and the result has more. This tab's session has run more than \
             reads, such as SET or USE, so Export runs the query again on that session. Run waits \
             until the export ends."
        );
        let memory_db = Source::Again {
            loaded: 200,
            connection: "scratch".into(),
            via: Via::Memory,
        };
        assert_eq!(
            memory_db.sentence(),
            "200 rows are loaded, and the result has more. This connection keeps its data in \
             memory, so Export runs the query again on this tab's session. Run waits until the \
             export ends."
        );
        let changes = Source::Loaded {
            rows: 200,
            why: OnlyLoaded::Changes,
        };
        assert_eq!(
            changes.sentence(),
            "This statement changes data, so querydo won't run it again. Export writes the 200 \
             rows loaded."
        );
        let gone = Source::Loaded {
            rows: 1,
            why: OnlyLoaded::SessionGone,
        };
        assert_eq!(
            gone.sentence(),
            "The session that read this result is closed, so querydo won't run the query again. \
             Export writes the 1 row loaded."
        );
        assert_eq!(memory.tone(), Tone::Info);
        assert_eq!(again.tone(), Tone::Info);
        assert_eq!(changes.tone(), Tone::Warn);
        assert_eq!(gone.tone(), Tone::Warn);
        assert!(again.runs_again() && inside.runs_again());
        assert!(!memory.runs_again() && !changes.runs_again());
        let picked = Source::Picked { rows: 1_204 };
        assert_eq!(
            picked.sentence(),
            "querydo writes the 1,204 selected rows from memory, in the order they show; the \
             query does not run again."
        );
        assert_eq!(picked.tone(), Tone::Info);
        assert!(!picked.runs_again());
    }

    #[test]
    fn a_file_is_claimed_by_one_export_at_a_time() {
        let path = std::env::temp_dir().join("qd-claim-test.csv");
        let first = Claim::take(&path).expect("free");
        assert!(Claim::take(&path).is_none());
        let other = Claim::take(&path.with_extension("json")).expect("another file");
        drop(first);
        assert!(Claim::take(&path).is_some());
        drop(other);
    }

    #[test]
    fn a_full_disk_is_told_from_other_errors() {
        assert!(disk_full(&io::Error::from_raw_os_error(28)));
        assert!(disk_full(&io::Error::from(io::ErrorKind::StorageFull)));
        assert!(!disk_full(&io::Error::from_raw_os_error(13)));
        assert!(!disk_full(&io::Error::other("no")));
    }

    #[test]
    fn the_unsaved_line_counts_rows() {
        assert_eq!(
            unsaved_sentence(2),
            "2 rows have unsaved edits. The file has the values in the database."
        );
        assert_eq!(
            unsaved_sentence(1),
            "1 row has unsaved edits. The file has the values in the database."
        );
    }

    #[test]
    fn the_files_written_and_left_are_named() {
        let paths = |names: &[&str]| -> Vec<PathBuf> {
            names
                .iter()
                .map(|name| PathBuf::from("/tmp").join(name))
                .collect()
        };
        assert_eq!(to_files(&paths(&["a.csv"])), "a.csv");
        assert_eq!(
            to_files(&paths(&["a-001.csv", "a-002.csv", "a-003.csv"])),
            "3 files, a-001.csv to a-003.csv,"
        );
        assert_eq!(left_sentence(&[]), None);
        assert_eq!(
            left_sentence(&paths(&["a-004.csv"])).as_deref(),
            Some("a-004.csv in that folder is from an earlier export. querydo left it as it is.")
        );
        assert_eq!(
            left_sentence(&paths(&["a-004.csv", "a-005.csv"])).as_deref(),
            Some(
                "a-004.csv and a-005.csv in that folder are from an earlier export. querydo \
                 left them as they are."
            )
        );
        let names: Vec<String> = (1..=7).map(|n| format!("{n}.csv")).collect();
        assert_eq!(all_names(&names[..3]), "1.csv, 2.csv and 3.csv");
        assert_eq!(some_names(&names[..3]), "1.csv, 2.csv, 3.csv");
        assert_eq!(all_names(&names), "1.csv, 2.csv, 3.csv and 4 more");
        assert_eq!(some_names(&names), "1.csv, 2.csv, 3.csv and 4 more");
        assert_eq!(some_names(&[]), "");
    }

    fn table(schema: Option<&str>, name: &str) -> InsertTable {
        InsertTable {
            schema: schema.map(str::to_owned),
            table: name.to_owned(),
        }
    }

    #[test]
    fn the_table_of_sql_insert_is_read_as_the_database_reads_it() {
        let pg = DbKind::Postgres;
        let parse = |text: &str, kind| InsertTable::parse(text, kind);
        assert_eq!(parse("orders", pg), Some(table(None, "orders")));
        assert_eq!(
            parse(" Public . Orders ", pg),
            Some(table(Some("public"), "orders"))
        );
        assert_eq!(
            parse(r#""Sales"."Order ""Items""""#, pg),
            Some(table(Some("Sales"), "Order \"Items\""))
        );
        assert_eq!(
            parse("Shop.`order items`", DbKind::MySql),
            Some(table(Some("Shop"), "order items"))
        );
        assert_eq!(
            parse("[dbo].[Order]]s]", DbKind::SqlServer),
            Some(table(Some("dbo"), "Order]s"))
        );
        // The server folds no letter but A to Z.
        assert_eq!(parse("ŠÁLEK_Káva", pg), Some(table(None, "ŠÁlek_káva")));
        for bad in [
            "", "a.b.c", "a.", ".a", "a b", "orders;", "a -- b", "'orders'", "\"\"",
        ] {
            assert_eq!(parse(bad, pg), None, "{bad}");
        }
        assert_eq!(table(Some("public"), "orders").shown(pg), "public.orders");
        assert_eq!(
            table(Some("sales"), "Order Items").shown(pg),
            r#"sales."Order Items""#
        );
        assert_eq!(table(None, "order").shown(DbKind::MySql), "`order`");
    }

    fn info(name: &str, auto: Option<AutoKind>, generated: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.to_owned(),
            type_name: "bigint".to_owned(),
            auto,
            generated: generated.then(|| Generated {
                expression: Some("subtotal + tax".to_owned()),
                stored: true,
            }),
            ..ColumnInfo::default()
        }
    }

    fn insert_for(kind: DbKind, known: bool, names: &[&str]) -> InsertFor {
        InsertFor {
            kind,
            table: known.then(|| table(Some("public"), "orders")),
            columns: names.iter().map(|name| column(name)).collect(),
            names: Vec::new(),
        }
    }

    fn column(name: &str) -> Column {
        Column {
            name: name.to_owned(),
            type_name: "int8".to_owned(),
            nullable: None,
            origin: None,
        }
    }

    #[test]
    fn sql_insert_says_which_columns_it_leaves_out_and_which_keep_their_numbers() {
        let pg = DbKind::Postgres;
        let orders = [
            info("id", Some(AutoKind::Identity { always: true }), false),
            info("total", None, true),
            info("status", None, false),
        ];
        let insert = insert_for(pg, true, &["id", "status", "total"]);
        let into = table(Some("public"), "orders");
        let sentence = |insert: &InsertFor, into: &InsertTable, columns: Option<&[ColumnInfo]>| {
            insert_sentence(insert, &insert_options(insert, into, columns, false, None))
        };
        assert_eq!(
            sentence(&insert, &into, Some(&orders)),
            Some(Ok(
                "**total** is a generated column, so the file leaves it out. **id** keeps \
                 its values: the INSERT says OVERRIDING SYSTEM VALUE, and the file ends by moving \
                 the identity past the largest id."
                    .to_owned()
            ))
        );
        // Not read yet: nothing to say.
        assert_eq!(sentence(&insert, &into, None), None);
        // Another table: its columns are not read, so every column is written.
        let options = insert_options(&insert, &table(None, "archive"), Some(&orders), true, None);
        assert_eq!(options.table_columns, None);
        assert_eq!(options.rows.map(|rows| rows.get()), Some(1));
        // A name without a schema is the result's own table.
        let options = insert_options(&insert, &table(None, "orders"), Some(&orders), false, None);
        assert!(options.table_columns.is_some());
        assert_eq!(options.rows, None);

        let serial = [info("id", Some(AutoKind::Serial), false)];
        assert_eq!(
            sentence(&insert_for(pg, true, &["id"]), &into, Some(&serial)),
            Some(Ok(
                "**id** keeps its values, and the file ends by moving its sequence past \
                 the largest id."
                    .to_owned()
            ))
        );
        let identity = [info(
            "id",
            Some(AutoKind::Identity { always: false }),
            false,
        )];
        let sqlserver = insert_for(DbKind::SqlServer, true, &["id"]);
        assert_eq!(
            sentence(&sqlserver, &into, Some(&identity)),
            Some(Ok(
                "**id** keeps its values: the file turns IDENTITY_INSERT on around the \
                 statements."
                    .to_owned()
            ))
        );
        let auto = [info("id", Some(AutoKind::AutoIncrement), false)];
        let mysql = insert_for(DbKind::MySql, true, &["id"]);
        assert_eq!(
            sentence(&mysql, &into, Some(&auto)),
            Some(Ok("**id** keeps its values.".to_owned()))
        );
        let two = [info("total", None, true), info("tax_total", None, true)];
        let insert = insert_for(pg, true, &["id", "total", "tax_total"]);
        assert_eq!(
            sentence(&insert, &into, Some(&two)),
            Some(Ok(
                "**total**, **tax_total** are generated columns, so the file leaves them out."
                    .to_owned()
            ))
        );
        // A result of no one table: every column, under its own name.
        let insert = insert_for(pg, false, &["id", "total"]);
        assert_eq!(
            sentence(&insert, &into, None),
            Some(Ok(
                "This result does not come from one table, so every column is written, \
                 under the names it has here."
                    .to_owned()
            ))
        );
        // A name twice cannot be written.
        let insert = insert_for(pg, true, &["id", "id"]);
        assert!(matches!(
            sentence(&insert, &into, Some(&orders)),
            Some(Err(_))
        ));
    }

    #[test]
    fn sql_insert_files_end_in_sql() {
        assert_eq!(
            file_name(Some("orders"), "Query 1", ExportFormat::Insert),
            "orders.sql"
        );
    }

    #[test]
    fn what_it_says_of_each_database() {
        let into = table(Some("public"), "orders");
        let mut said = String::new();
        for kind in DbKind::ALL {
            said.push_str(&format!("{kind:?}\n"));
            for auto in [
                AutoKind::Identity { always: true },
                AutoKind::Identity { always: false },
                AutoKind::Serial,
                AutoKind::AutoIncrement,
                AutoKind::RowId,
            ] {
                let insert = insert_for(kind, true, &["id"]);
                let columns = [info("id", Some(auto), false)];
                let options = insert_options(&insert, &into, Some(&columns), false, None);
                let sentence = insert_sentence(&insert, &options);
                said.push_str(&format!("  {auto:?}: {sentence:?}\n"));
            }
            for text in [
                "Orders",
                " Public . Orders ",
                "\"Sales\".\"a\"\"b\"",
                "`Shop`.`a``b`",
                "[dbo].[a]]b]",
                "a b",
                "a.b.c",
                "\"\"",
            ] {
                said.push_str(&format!("  {text}: {:?}\n", InsertTable::parse(text, kind)));
            }
            let other = table(Some("PUBLIC"), "Orders");
            said.push_str(&format!("  one table: {}\n", into.names(&other, kind)));
        }
        insta::assert_snapshot!(said);
    }
}
