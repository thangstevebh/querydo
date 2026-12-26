//! Import CSV… of a table: the preview, the import and its progress, and how it ended, in one
//! dialog. The import runs on a session of its own, never a tab's, in one transaction.

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{ColumnInfo, DbKind, Error};
use qd_engine::{ImportError, ImportProgress, ImportSummary, Metadata, SessionHandle, SourceError};
use qd_import::{
    ColumnMap, CsvOptions, CsvReader, CsvSource, MapError, Record, labels, name_choices,
    position_choices, sniff, sniff_as,
};
use qd_store::{SavedConnection, Status};
use rust_i18n::t;
use tokio::runtime::Handle;
use tokio::sync::watch;

use crate::bridge::EngineBridge;
use crate::connect::{self, Credentials};
use crate::dialog::{self, Confirm, Dismiss};
use crate::file_panel;
use crate::history::{Recorder, Target};
use crate::result::{self, count};
use crate::theme::{TEXT_SM, color, tokens};
use crate::ui::Tone;
use crate::ui::button::Look;
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::segmented::Segmented;
use crate::ui::toggle::Checkbox;
use crate::ui::{self, Size};
use crate::watchdog;

/// The files the open panel enables.
pub const EXTENSIONS: &[&str] = &["csv", "tsv", "txt"];
/// Rows of the file the preview shows.
pub const PREVIEW_ROWS: usize = 20;
const PREVIEW_WIDTH: f32 = 860.;
const RESULT_WIDTH: f32 = 600.;
/// Columns share the preview until they would be narrower than this; past that it scrolls.
const COLUMN_MIN: f32 = 120.;
const LINE_WIDTH: f32 = 56.;
/// Inside the borders of the panel and the preview, and the padding of the body.
const PREVIEW_INSIDE: f32 = PREVIEW_WIDTH - 2. - 40. - 2.;
/// How often the progress is drawn again while the import runs.
const TICK: Duration = Duration::from_millis(100);

/// The table an import goes into.
#[derive(Clone)]
pub struct ImportTarget {
    pub saved: SavedConnection,
    pub kind: DbKind,
    pub metadata: Metadata,
    pub namespace: String,
    pub table: String,
    /// As Select Rows writes it: `orders`, or `sales.orders` outside the default schema.
    pub in_sql: String,
}

pub enum ImportEvent {
    Closed,
    /// Select Rows of the last screen: a new tab on the connection running `sql`.
    SelectRows(Box<SavedConnection>, String),
}

/// What the file holds, once read.
struct FileState {
    path: PathBuf,
    size: u64,
    /// The delimiter and header the app guessed ("Detected from the file").
    guessed_delimiter: u8,
    /// The first record by the delimiter in use: the names when it is a header.
    first: Vec<String>,
}

enum FileProblem {
    NotUtf8,
    Empty,
    Unreadable(String),
}

enum Stage {
    Preview,
    Running(Running),
    Done(Done),
    Failed(Failed),
    Cancelled { rows: u64 },
}

struct Running {
    /// `None` while the session opens.
    session: Option<SessionHandle>,
    progress: watch::Receiver<ImportProgress>,
    started: Instant,
    size: u64,
    cancelling: bool,
}

struct Done {
    rows: u64,
    elapsed: Duration,
    skipped: Vec<String>,
}

/// The first line, then label and value pairs (error).
struct Failed {
    headline: SharedString,
    rows: Vec<(SharedString, SharedString)>,
}

impl Failed {
    fn copied(&self) -> String {
        let mut text = self.headline.to_string();
        for (label, value) in &self.rows {
            text.push('\n');
            text.push_str(&format!("{label}: {value}"));
        }
        text
    }
}

pub struct ImportDialog {
    target: ImportTarget,
    kind: DbKind,
    runtime: Handle,
    /// `None` while they are read.
    columns: Option<Result<Arc<Vec<ColumnInfo>>, String>>,
    file: Option<Result<FileState, FileProblem>>,
    /// The file being read; its name shows before it is read.
    path: PathBuf,
    delimiter: u8,
    header: bool,
    /// The user set the header: a new delimiter does not guess it again.
    header_chosen: bool,
    null_text: Entity<InputState>,
    /// The table column each file column goes to.
    choices: Vec<Option<String>>,
    preview: Option<Result<Vec<Record>, String>>,
    /// The file column whose chooser is open.
    menu: Option<(usize, Entity<MenuState>)>,
    stage: Stage,
    fields: ScrollHandle,
    focus: FocusHandle,
    main_focus: FocusHandle,
    load_work: Option<Task<()>>,
    preview_work: Option<Task<()>>,
    run_work: Option<Task<()>>,
    tick_work: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ImportEvent> for ImportDialog {}

impl ImportDialog {
    pub fn new(
        target: ImportTarget,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let null_text =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("import.null_none")));
        let subscriptions = vec![cx.subscribe(&null_text, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.read_preview(cx);
            }
        })];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let kind = target.kind;
        let runtime = cx.global::<EngineBridge>().runtime();
        let mut this = Self {
            target,
            kind,
            runtime,
            columns: None,
            file: None,
            path: path.clone(),
            delimiter: b',',
            header: true,
            header_chosen: false,
            null_text,
            choices: Vec::new(),
            preview: None,
            menu: None,
            stage: Stage::Preview,
            focus,
            fields: ScrollHandle::new(),
            main_focus: cx.focus_handle(),
            load_work: None,
            preview_work: None,
            run_work: None,
            tick_work: None,
            _subscriptions: subscriptions,
        };
        this.load_columns(path, cx);
        this
    }

    /// The table's columns, then the file: the header is guessed against the column names.
    fn load_columns(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let opening =
            connect::connect_metadata(self.target.saved.clone(), self.target.metadata.clone(), cx);
        let metadata = self.target.metadata.clone();
        let (namespace, table) = (self.target.namespace.clone(), self.target.table.clone());
        let runtime = self.runtime.clone();
        self.load_work = Some(cx.spawn(async move |this, cx| {
            let columns = match opening.await {
                Err(failure) => Err(failure.reason.to_string()),
                Ok(()) => {
                    let read = runtime.spawn(async move {
                        metadata
                            .columns(&namespace, &[table.as_str()])
                            .await
                            .map(|mut found| found.remove(&table))
                    });
                    match read.await {
                        Ok(Ok(Some(columns))) => Ok(columns),
                        Ok(Ok(None)) => Err(t!("import.table_gone").to_string()),
                        Ok(Err(error)) => Err(result::error_text(&error)),
                        Err(error) => Err(error.to_string()),
                    }
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.columns = Some(columns);
                this.load_file(path, cx);
            });
        }));
    }

    fn column_names(&self) -> Vec<String> {
        match &self.columns {
            Some(Ok(columns)) => columns.iter().map(|column| column.name.clone()).collect(),
            _ => Vec::new(),
        }
    }

    /// Reads the start of `path`: its delimiter, header and first record.
    fn load_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.path = path.clone();
        self.file = None;
        self.preview = None;
        self.header_chosen = false;
        self.menu = None;
        cx.notify();
        let names = self.column_names();
        let read = cx.background_executor().spawn(async move {
            let size = std::fs::metadata(&path).map(|found| found.len());
            let sniffed = sniff(&path, &names);
            (path, size, sniffed)
        });
        self.load_work = Some(cx.spawn(async move |this, cx| {
            let (path, size, sniffed) = read.await;
            let _ = this.update(cx, |this, cx| {
                let file = match (size, sniffed) {
                    (Err(error), _) => Err(FileProblem::Unreadable(io_text(&error))),
                    (_, Err(SourceError::NotUtf8 { .. })) => Err(FileProblem::NotUtf8),
                    (_, Err(error)) => Err(FileProblem::Unreadable(source_text(&error))),
                    (Ok(_), Ok(sniffed)) if sniffed.first.is_empty() => Err(FileProblem::Empty),
                    (Ok(size), Ok(sniffed)) => {
                        this.delimiter = sniffed.delimiter;
                        this.header = sniffed.header;
                        Ok(FileState {
                            path,
                            size,
                            guessed_delimiter: sniffed.delimiter,
                            first: sniffed.first,
                        })
                    }
                };
                this.file = Some(file);
                this.guess_choices();
                this.read_preview(cx);
            });
        }));
    }

    /// The choices of the map before the user changes any: by name with a header, else in order.
    fn guess_choices(&mut self) {
        let (Some(Ok(columns)), Some(Ok(file))) = (&self.columns, &self.file) else {
            self.choices.clear();
            return;
        };
        self.choices = if self.header {
            name_choices(&file.first, columns)
        } else {
            position_choices(file.first.len(), columns)
        };
    }

    fn set_delimiter(&mut self, delimiter: u8, cx: &mut Context<Self>) {
        if delimiter == self.delimiter {
            return;
        }
        self.delimiter = delimiter;
        self.menu = None;
        let path = self.path.clone();
        let names = self.column_names();
        let read = cx
            .background_executor()
            .spawn(async move { sniff_as(&path, delimiter, &names) });
        self.load_work = Some(cx.spawn(async move |this, cx| {
            let sniffed = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.delimiter != delimiter {
                    return;
                }
                match sniffed {
                    Ok(sniffed) => {
                        if !this.header_chosen {
                            this.header = sniffed.header;
                        }
                        if let Some(Ok(file)) = &mut this.file {
                            file.first = sniffed.first;
                        }
                    }
                    Err(SourceError::NotUtf8 { .. }) => {
                        this.file = Some(Err(FileProblem::NotUtf8));
                    }
                    Err(error) => {
                        this.file = Some(Err(FileProblem::Unreadable(source_text(&error))));
                    }
                }
                this.guess_choices();
                this.read_preview(cx);
            });
        }));
        cx.notify();
    }

    fn set_header(&mut self, header: bool, cx: &mut Context<Self>) {
        self.header = header;
        self.header_chosen = true;
        self.menu = None;
        self.guess_choices();
        self.read_preview(cx);
    }

    fn null_text(&self, cx: &App) -> Option<String> {
        let text = self.null_text.read(cx).value().to_string();
        (!text.is_empty()).then_some(text)
    }

    /// The first [`PREVIEW_ROWS`] rows by the settings shown.
    fn read_preview(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.file, Some(Ok(_))) {
            self.preview = None;
            cx.notify();
            return;
        }
        let path = self.path.clone();
        let (delimiter, header) = (self.delimiter, self.header);
        let null_text = self.null_text(cx);
        let read = cx
            .background_executor()
            .spawn(async move { preview(&path, delimiter, header, null_text) });
        self.preview_work = Some(cx.spawn(async move |this, cx| {
            let rows = read.await;
            let _ = this.update(cx, |this, cx| {
                this.preview = Some(rows.map_err(|error| source_text(&error)));
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn labels(&self) -> Vec<String> {
        match &self.file {
            Some(Ok(file)) if self.header => file.first.clone(),
            Some(Ok(file)) => labels(file.first.len()),
            _ => Vec::new(),
        }
    }

    /// The map Import runs with, or why Import is off.
    fn map(&self) -> Result<ColumnMap, SharedString> {
        let columns = match &self.columns {
            Some(Ok(columns)) => columns,
            _ => return Err(SharedString::default()),
        };
        if !matches!(self.file, Some(Ok(_))) {
            return Err(SharedString::default());
        }
        ColumnMap::chosen(self.labels(), &self.choices, columns, self.kind).map_err(|error| {
            match error {
                MapError::NoColumns => t!("import.no_columns", table = self.target.table),
                MapError::Binary { column, type_name } => {
                    t!("import.binary", column = column, type_name = type_name)
                }
                MapError::Twice { column } => t!("import.twice", column = column),
                MapError::Unknown { column } => {
                    t!("import.unknown", column = column, table = self.target.table)
                }
            }
            .into()
        })
    }

    fn choose(
        &mut self,
        file_column: usize,
        choice: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(slot) = self.choices.get_mut(file_column) {
            *slot = choice;
        }
        self.close_menu(window, cx);
    }

    fn open_menu(&mut self, file_column: usize, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.menu.as_ref().map(|(open, _)| *open);
        self.close_menu(window, cx);
        if open == Some(file_column) {
            return;
        }
        let current = self.choices.get(file_column).cloned().flatten();
        let columns: &[ColumnInfo] = match &self.columns {
            Some(Ok(columns)) => columns,
            _ => &[],
        };
        let checked = match &current {
            None => Some(0),
            Some(name) => columns
                .iter()
                .position(|column| &column.name == name)
                .map(|ix| ix + 1),
        };
        let state = ui::menu::open(1 + columns.len(), checked, window, cx);
        self.menu = Some((file_column, state));
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, state)) = self.menu.take() {
            ui::menu::restore_focus(&state, window, cx);
            cx.notify();
        }
    }

    fn choose_file(&mut self, cx: &mut Context<Self>) {
        let start = self.path.parent().map(Path::to_owned);
        let chosen = file_panel::choose_file(start, EXTENSIONS, cx);
        self.load_work = Some(cx.spawn(async move |this, cx| {
            if let Some(path) = chosen.await {
                let _ = this.update(cx, |this, cx| this.load_file(path, cx));
            }
        }));
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.stage, Stage::Preview) {
            return;
        }
        let Ok(map) = self.map() else {
            return;
        };
        let Some(Ok(file)) = &self.file else {
            return;
        };
        let (path, size) = (file.path.clone(), file.size);
        let options = CsvOptions {
            delimiter: self.delimiter,
            header: self.header,
            null_text: self.null_text(cx),
        };
        let source = match CsvSource::open(&path, &options, &map) {
            Ok(source) => source,
            Err(error) => {
                self.file = Some(Err(FileProblem::Unreadable(source_text(&error))));
                cx.notify();
                return;
            }
        };
        let skipped: Vec<String> = map.skipped().into_iter().map(str::to_owned).collect();
        let target = map.target(
            Some(self.target.namespace.clone()),
            self.target.table.clone(),
        );
        let (sent, progress) = watch::channel(ImportProgress::default());
        self.menu = None;
        self.stage = Stage::Running(Running {
            session: None,
            progress,
            started: Instant::now(),
            size,
            cancelling: false,
        });
        window.focus(&self.main_focus, cx);
        self.tick(cx);

        let saved = self.target.saved.clone();
        let options = cx.global::<EngineBridge>().engine().session_options();
        let opening = connect::open_session(
            saved.config.clone(),
            Credentials::saved(&saved),
            None,
            options,
            cx,
        );
        let runtime = self.runtime.clone();
        let recorder = Recorder::new(
            Target {
                connection: saved.id,
                name: saved.name.clone(),
                kind: self.kind.into(),
            },
            cx,
        );
        let table =
            crate::tree::qualified(&self.target.namespace, &self.target.table, false, self.kind);
        let file = file_name(&path);
        let history = move |rows: Option<u64>| {
            let (file, table) = (file.clone(), table.clone());
            match rows {
                Some(1) => t!("import.history_one_row", file = file, table = table),
                Some(rows) => t!(
                    "import.history_rows",
                    file = file,
                    table = table,
                    rows = count(rows as usize)
                ),
                None => t!("import.history", file = file, table = table),
            }
            .to_string()
        };
        let texts = (history(None), history);
        self.run_work = Some(cx.spawn_in(window, async move |this, cx| {
            let session = match opening.await {
                Ok((session, _)) => session,
                Err(failure) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.failed(
                            not_connected(&this.target.saved.name, &failure.reason),
                            window,
                            cx,
                        )
                    });
                    return;
                }
            };
            let cancelled = this
                .update(cx, |this, _| match &mut this.stage {
                    Stage::Running(running) => {
                        running.session = Some(session.clone());
                        running.cancelling
                    }
                    _ => true,
                })
                .unwrap_or(true);
            if cancelled {
                runtime.spawn(session.close());
                if let Some(recorder) = &recorder {
                    let text = texts.0.clone();
                    let now = SystemTime::now();
                    recorder.imported(text, now, Duration::ZERO, Status::Cancelled, None, None);
                }
                let _ = this.update_in(cx, |this, window, cx| this.cancelled(0, window, cx));
                return;
            }
            let started_at = SystemTime::now();
            let started = Instant::now();
            let job = runtime.spawn({
                let session = session.clone();
                async move { session.import(target, Box::new(source), sent).await }
            });
            let imported = job.await;
            runtime.spawn(session.close());
            let (no_rows, with_rows) = texts;
            let _ = this.update_in(cx, |this, window, cx| {
                let imported = imported.unwrap_or_else(|error| {
                    Err(ImportError::Query(Error::ConnectionLost {
                        message: error.to_string(),
                    }))
                });
                let duration = match &imported {
                    Ok(summary) => summary.elapsed,
                    Err(_) => started.elapsed(),
                };
                let (status, rows, error) = match &imported {
                    Ok(summary) => (Status::Ok, Some(summary.rows_inserted), None),
                    Err(ImportError::Query(Error::Cancelled)) => (Status::Cancelled, None, None),
                    Err(error) => (Status::Error, None, Some(error.to_string())),
                };
                if let Some(recorder) = &recorder {
                    let text = match rows {
                        Some(rows) => with_rows(Some(rows)),
                        None => no_rows.clone(),
                    };
                    recorder.imported(text, started_at, duration, status, rows, error);
                }
                this.finished(imported, skipped, window, cx);
            });
        }));
        cx.notify();
    }

    /// Draws the progress again until the import ends.
    fn tick(&mut self, cx: &mut Context<Self>) {
        self.tick_work = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let running = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        matches!(this.stage, Stage::Running(_))
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        }));
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        let Stage::Running(running) = &mut self.stage else {
            return;
        };
        if running.cancelling {
            return;
        }
        running.cancelling = true;
        if let Some(session) = running.session.clone() {
            self.runtime.spawn(async move {
                if let Err(error) = session.cancel().await {
                    tracing::warn!("the import was not cancelled: {error}");
                }
            });
        }
        cx.notify();
    }

    fn finished(
        &mut self,
        imported: Result<ImportSummary, ImportError>,
        skipped: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows_sent = match &self.stage {
            Stage::Running(running) => running.progress.borrow().rows_sent,
            _ => 0,
        };
        match imported {
            Ok(summary) => {
                self.stage = Stage::Done(Done {
                    rows: summary.rows_inserted,
                    elapsed: summary.elapsed,
                    skipped,
                });
                window.focus(&self.main_focus, cx);
                cx.notify();
            }
            Err(ImportError::Query(Error::Cancelled)) => self.cancelled(rows_sent, window, cx),
            Err(error) => {
                let failed = self.failure(&error);
                self.failed(failed, window, cx)
            }
        }
    }

    fn cancelled(&mut self, rows: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Cancelled { rows };
        window.focus(&self.main_focus, cx);
        cx.notify();
    }

    fn failed(&mut self, failed: Failed, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Failed(failed);
        window.focus(&self.main_focus, cx);
        cx.notify();
    }

    fn failure(&self, error: &ImportError) -> Failed {
        let table = &self.target.table;
        let line_label: SharedString = t!("import.line").into();
        let column_label: SharedString = t!("import.column").into();
        let server_label: SharedString = t!("import.server").into();
        let not_sent: SharedString = t!("import.not_sent").into();
        let stopped_at = |line: u64| -> SharedString {
            t!(
                "import.stopped_at",
                line = count(line as usize),
                table = table
            )
            .into()
        };
        match error {
            ImportError::Row(row) => {
                let mut rows = vec![(line_label, count(row.line as usize).into())];
                if let Some(column) = &row.column {
                    rows.push((column_label, column.clone().into()));
                    rows.push((
                        t!("import.value").into(),
                        row.value
                            .clone()
                            .unwrap_or_else(|| "NULL".to_owned())
                            .into(),
                    ));
                }
                rows.push((
                    server_label,
                    result::error_text(&Error::Database(row.error.clone())).into(),
                ));
                Failed {
                    headline: stopped_at(row.line),
                    rows,
                }
            }
            ImportError::Read(source) => match source {
                SourceError::Cells {
                    line,
                    cells,
                    expected,
                } => Failed {
                    headline: stopped_at(*line),
                    rows: vec![
                        (line_label, count(*line as usize).into()),
                        (
                            column_label,
                            t!("import.cells", cells = cells, expected = expected).into(),
                        ),
                        (server_label, not_sent),
                    ],
                },
                SourceError::NotUtf8 { line } => Failed {
                    headline: stopped_at(*line),
                    rows: vec![
                        (line_label, count(*line as usize).into()),
                        (column_label, t!("import.not_utf8_line").into()),
                        (server_label, not_sent),
                    ],
                },
                SourceError::Unclosed { line } => Failed {
                    headline: stopped_at(*line),
                    rows: vec![
                        (line_label, count(*line as usize).into()),
                        (column_label, t!("import.unclosed").into()),
                        (server_label, not_sent),
                    ],
                },
                SourceError::Io(error) => Failed {
                    headline: t!("import.stopped", table = table).into(),
                    rows: vec![(t!("import.file").into(), io_text(error).into())],
                },
            },
            ImportError::Query(error) => Failed {
                headline: t!("import.stopped", table = table).into(),
                rows: vec![(server_label, result::error_text(error).into())],
            },
            ImportError::ReadOnly | ImportError::NoColumns => Failed {
                headline: t!("import.stopped", table = table).into(),
                rows: vec![(server_label, error.to_string().into())],
            },
        }
    }

    /// Back: the preview again, with the same settings; the file is read again, as it may
    /// have been fixed.
    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Preview;
        window.focus(&self.focus, cx);
        let (delimiter, header, chosen) = (self.delimiter, self.header, self.header_chosen);
        let choices = self.choices.clone();
        let path = self.path.clone();
        let names = self.column_names();
        let read = cx.background_executor().spawn(async move {
            let size = std::fs::metadata(&path).map(|found| found.len());
            (size, sniff_as(&path, delimiter, &names))
        });
        self.load_work = Some(cx.spawn(async move |this, cx| {
            let (size, sniffed) = read.await;
            let _ = this.update(cx, |this, cx| {
                match (size, sniffed, this.file.take()) {
                    (Ok(size), Ok(sniffed), Some(Ok(mut file))) if !sniffed.first.is_empty() => {
                        file.size = size;
                        let same = sniffed.first.len() == file.first.len();
                        file.first = sniffed.first;
                        this.file = Some(Ok(file));
                        this.header = header;
                        this.header_chosen = chosen;
                        if same {
                            this.choices = choices;
                        } else {
                            this.guess_choices();
                        }
                    }
                    (Err(error), _, _) => {
                        this.file = Some(Err(FileProblem::Unreadable(io_text(&error))));
                    }
                    (_, Err(SourceError::NotUtf8 { .. }), _) => {
                        this.file = Some(Err(FileProblem::NotUtf8));
                    }
                    (_, Err(error), _) => {
                        this.file = Some(Err(FileProblem::Unreadable(source_text(&error))));
                    }
                    (_, Ok(_), file) => {
                        this.file = Some(match file {
                            Some(Ok(_)) | None => Err(FileProblem::Empty),
                            Some(Err(problem)) => Err(problem),
                        });
                    }
                }
                this.read_preview(cx);
            });
        }));
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.stage, Stage::Running(_)) {
            cx.emit(ImportEvent::Closed);
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            self.close_menu(window, cx);
            return;
        }
        match self.stage {
            Stage::Preview => self.import(window, cx),
            Stage::Running(_) => {}
            Stage::Done(_) | Stage::Failed(_) | Stage::Cancelled { .. } => self.close(cx),
        }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            self.close_menu(window, cx);
            return;
        }
        match self.stage {
            Stage::Running(_) => self.cancel(cx),
            _ => self.close(cx),
        }
    }

    fn select_rows(&mut self, cx: &mut Context<Self>) {
        let sql = format!("select * from {};", self.target.in_sql);
        cx.emit(ImportEvent::SelectRows(
            Box::new(self.target.saved.clone()),
            sql,
        ));
    }

    fn copy_error(&mut self, cx: &mut Context<Self>) {
        if let Stage::Failed(failed) = &self.stage {
            cx.write_to_clipboard(ClipboardItem::new_string(failed.copied()));
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self.stage, Stage::Running(_))
    }
}

impl Drop for ImportDialog {
    /// The window closed under a running import: it is cancelled and rolled back.
    fn drop(&mut self) {
        if let Stage::Running(Running {
            session: Some(session),
            ..
        }) = &self.stage
        {
            let session = session.clone();
            self.runtime.spawn(async move {
                let _ = session.cancel().await;
                let _ = session.close().await;
            });
        }
    }
}

/// The records of the preview: [`PREVIEW_ROWS`] after the header.
fn preview(
    path: &Path,
    delimiter: u8,
    header: bool,
    null_text: Option<String>,
) -> Result<Vec<Record>, SourceError> {
    let file = File::open(path)?;
    let mut reader = CsvReader::new(BufReader::new(file), delimiter, null_text);
    if header {
        reader.next_record()?;
    }
    let mut records = Vec::with_capacity(PREVIEW_ROWS);
    while records.len() < PREVIEW_ROWS {
        match reader.next_record()? {
            Some(record) => records.push(record),
            None => break,
        }
    }
    Ok(records)
}

fn column_width(columns: usize) -> f32 {
    ((PREVIEW_INSIDE - LINE_WIDTH) / columns.max(1) as f32)
        .floor()
        .max(COLUMN_MIN)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn io_text(error: &std::io::Error) -> String {
    crate::export::io_text(error)
}

fn source_text(error: &SourceError) -> String {
    match error {
        SourceError::Io(error) => io_text(error),
        error => error.to_string(),
    }
}

fn not_connected(name: &str, reason: &str) -> Failed {
    Failed {
        headline: t!("import.not_connected", connection = name, reason = reason).into(),
        rows: Vec::new(),
    }
}

/// `**note**, **extra**`: names in bold for [`ui::message::rich`].
fn bold_list(names: &[&str]) -> String {
    names
        .iter()
        .map(|name| format!("**{name}**"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The warning under the preview: file columns not imported, and table columns left to their
/// default.
pub fn column_note(
    labels: &[String],
    choices: &[Option<String>],
    columns: &[ColumnInfo],
    table: &str,
) -> Option<String> {
    let mut absent = Vec::new();
    let mut chosen_skip = Vec::new();
    for (label, choice) in labels.iter().zip(choices) {
        if choice.is_some() {
            continue;
        }
        if columns
            .iter()
            .any(|column| column.name.eq_ignore_ascii_case(label))
        {
            chosen_skip.push(label.as_str());
        } else {
            absent.push(label.as_str());
        }
    }
    // A column whose file column was skipped on purpose is told once, as skipped.
    let defaulted: Vec<&str> = columns
        .iter()
        .map(|column| column.name.as_str())
        .filter(|name| !choices.iter().flatten().any(|chosen| chosen == name))
        .filter(|name| {
            !chosen_skip
                .iter()
                .any(|skip| skip.eq_ignore_ascii_case(name))
        })
        .collect();
    let mut parts = Vec::new();
    match absent.len() {
        0 => {}
        1 => parts.push(t!(
            "import.absent_one",
            names = bold_list(&absent),
            table = table
        )),
        _ => parts.push(t!(
            "import.absent_many",
            names = bold_list(&absent),
            table = table
        )),
    }
    match chosen_skip.len() {
        0 => {}
        1 => parts.push(t!("import.skipped_one", names = bold_list(&chosen_skip))),
        _ => parts.push(t!("import.skipped_many", names = bold_list(&chosen_skip))),
    }
    match defaulted.len() {
        0 => {}
        1 => parts.push(t!("import.defaulted_one", names = bold_list(&defaulted))),
        _ => parts.push(t!("import.defaulted_many", names = bold_list(&defaulted))),
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn delimiter_name(delimiter: u8) -> SharedString {
    match delimiter {
        b',' => t!("import.comma"),
        b';' => t!("import.semicolon"),
        b'\t' => t!("import.tab"),
        _ => t!("import.pipe"),
    }
    .into()
}

fn delimiter_id(delimiter: u8) -> &'static str {
    match delimiter {
        b',' => "delimiter-comma",
        b';' => "delimiter-semicolon",
        b'\t' => "delimiter-tab",
        _ => "delimiter-pipe",
    }
}

impl ImportDialog {
    fn hint(id: &'static str, text: SharedString, tone_color: u32) -> AnyElement {
        div()
            .id(id)
            .mt(px(3.))
            .text_size(px(TEXT_SM))
            .text_color(color(tone_color))
            .test_support()
            .aria_label(text.clone())
            .child(text)
            .into_any_element()
    }

    /// As the Export dialog's Format.
    fn delimiters(&self, cx: &mut Context<Self>) -> Segmented {
        let selected = qd_import::DELIMITERS
            .iter()
            .position(|delimiter| *delimiter == self.delimiter)
            .unwrap_or_default();
        qd_import::DELIMITERS.into_iter().fold(
            Segmented::new(
                "import-delimiter",
                selected,
                dialog::background(cx),
                ui::listen_with(cx, |this: &mut Self, ix: usize, _, cx| {
                    this.set_delimiter(qd_import::DELIMITERS[ix], cx)
                }),
            ),
            |segments, delimiter| {
                segments.choice(delimiter_id(delimiter), delimiter_name(delimiter))
            },
        )
    }

    fn check(&self, cx: &mut Context<Self>) -> Checkbox {
        let on = self.header;
        Checkbox::new(
            "import-header",
            t!("import.column_names"),
            on,
            dialog::background(cx),
            ui::listen(cx, move |this: &mut Self, _, cx| this.set_header(!on, cx)),
        )
    }

    fn file_row(&self, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        let shown: SharedString = connect::home_as_tilde(&self.path).into();
        let hint = match &self.file {
            None => Self::hint("import-file-hint", t!("import.reading").into(), tokens.fg2),
            Some(Ok(file)) => Self::hint(
                "import-file-hint",
                t!("import.file_size", size = size_text(file.size)).into(),
                tokens.fg2,
            ),
            Some(Err(FileProblem::NotUtf8)) => Self::hint(
                "import-file-hint",
                t!("import.not_utf8_hint").into(),
                tokens.err,
            ),
            Some(Err(FileProblem::Empty)) => Self::hint(
                "import-file-hint",
                t!("import.empty", file = file_name(&self.path)).into(),
                tokens.err,
            ),
            Some(Err(FileProblem::Unreadable(reason))) => Self::hint(
                "import-file-hint",
                t!("import.unreadable", reason = reason).into(),
                tokens.err,
            ),
        };
        v_flex()
            .child(
                h_flex()
                    .gap(px(8.))
                    .min_w_0()
                    .child(
                        div()
                            .id("import-file")
                            .test_support()
                            .aria_label(shown.clone())
                            .flex_1()
                            .min_w_0()
                            .h(px(28.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .bg(color(tokens.bg))
                            .border_1()
                            .border_color(color(tokens.edge))
                            .child(div().truncate().text_ellipsis_start().child(shown)),
                    )
                    .child(
                        ui::button::on_body(
                            ui::button::button(
                                "import-choose",
                                None,
                                t!("import.choose"),
                                Look::Plain,
                                cx,
                            ),
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.choose_file(cx))),
                    ),
            )
            .child(hint)
    }

    fn column_menu(
        &self,
        file_column: usize,
        state: &Entity<MenuState>,
        cx: &mut Context<Self>,
    ) -> Menu {
        let current = self.choices.get(file_column).cloned().flatten();
        let skip = MenuItem::new("map-skip", t!("import.skip"))
            .checked(current.is_none())
            .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                this.choose(file_column, None, window, cx)
            }));
        let columns: Vec<_> = match &self.columns {
            Some(Ok(columns)) => columns
                .iter()
                .enumerate()
                .map(|(ix, column)| {
                    let name = column.name.clone();
                    MenuItem::new(("map-column", ix), name.clone())
                        .checked(current.as_deref() == Some(name.as_str()))
                        .trail(column.type_name.clone())
                        .rule_before(ix == 0)
                        .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                            this.choose(file_column, Some(name.clone()), window, cx)
                        }))
                })
                .collect(),
            _ => Vec::new(),
        };
        Menu::new(
            "import-column-menu",
            state,
            240.,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_menu(window, cx)
            }),
        )
        .item(skip)
        .items(columns)
        .nothing(|text| t!("menu.no_columns", text = text).into())
    }

    fn preview_table(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let labels = self.labels();
        let mono = crate::theme::code_font(cx);
        let code_size = px(crate::theme::code_text_sm(cx));
        let rows = match &self.preview {
            Some(Ok(rows)) => rows.as_slice(),
            _ => &[],
        };
        let column_width = column_width(labels.len());
        let width = LINE_WIDTH + column_width * labels.len() as f32;
        let cell = |content: AnyElement, w: f32| {
            div()
                .w(px(w))
                .flex_none()
                .px(px(8.))
                .border_r_1()
                .border_color(color(tokens.line))
                .overflow_hidden()
                .child(content)
        };
        let mut header = h_flex()
            .items_start()
            .bg(color(tokens.panel))
            .border_b_1()
            .border_color(color(tokens.line))
            .child(cell(
                div()
                    .pt(px(6.))
                    .text_color(color(tokens.fg2))
                    .child(t!("import.line"))
                    .into_any_element(),
                LINE_WIDTH,
            ));
        for (ix, label) in labels.iter().enumerate() {
            let choice = self.choices.get(ix).cloned().flatten();
            let skip = choice.is_none();
            let shown: SharedString = choice
                .clone()
                .unwrap_or_else(|| t!("import.skip").into())
                .into();
            let open = self.menu.as_ref().filter(|(open, _)| *open == ix);
            let pick = ui::picker::picker(
                ("map", ix),
                Size::Small,
                open.is_some(),
                tokens.panel,
                ui::listen(cx, move |this: &mut Self, window, cx| {
                    this.open_menu(ix, window, cx)
                }),
                cx,
            )
            .accessibility_label(shown.clone())
            .w_full()
            .mt(px(5.))
            .text_color(color(if skip { tokens.fg2 } else { tokens.fg }))
            .child(ui::picker::value(shown))
            .child(ui::picker::chevron(cx));
            header = header.child(cell(
                v_flex()
                    .py(px(6.))
                    .child(
                        div()
                            .id(("file-column", ix))
                            .test_support()
                            .aria_label(SharedString::from(label.clone()))
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color(if skip { tokens.fg2 } else { tokens.fg }))
                            .child(label.clone()),
                    )
                    .child(
                        div()
                            .relative()
                            .child(pick)
                            .when_some(open, |this, (_, state)| {
                                this.child(ui::menu::below(self.column_menu(ix, state, cx), false))
                            }),
                    )
                    .into_any_element(),
                column_width,
            ));
        }
        let mut table = v_flex().w(px(width)).min_w_full().child(header);
        for (row_ix, record) in rows.iter().enumerate() {
            let mut line = h_flex()
                .id(("preview-row", row_ix))
                .test_support()
                .aria_label(SharedString::from(record.line.to_string()))
                .h(px(crate::theme::grid_row(cx)))
                .border_b_1()
                .border_color(color(tokens.line))
                .child(cell(
                    div()
                        .text_right()
                        .text_color(color(tokens.fg2))
                        .font_family(mono.clone())
                        .text_size(code_size)
                        .child(record.line.to_string())
                        .into_any_element(),
                    LINE_WIDTH,
                ));
            for ix in 0..labels.len() {
                let skip = self.choices.get(ix).is_none_or(Option::is_none);
                let content = match record.cells.get(ix) {
                    Some(Some(text)) => div()
                        .id(("cell", row_ix * labels.len() + ix))
                        .test_support()
                        .aria_label(SharedString::from(text.clone()))
                        .truncate()
                        .font_family(mono.clone())
                        .text_size(code_size)
                        .text_color(color(if skip { tokens.fg2 } else { tokens.fg }))
                        .child(text.replace(['\n', '\r'], " "))
                        .into_any_element(),
                    Some(None) => div()
                        .id(("cell", row_ix * labels.len() + ix))
                        .test_support()
                        .aria_label("NULL")
                        .italic()
                        .text_color(color(tokens.fg2))
                        .child("NULL")
                        .into_any_element(),
                    None => div().into_any_element(),
                };
                line = line.child(cell(content, column_width));
            }
            table = table.child(line);
        }
        div()
            .id("import-preview")
            .test_support()
            .max_h(px(236.))
            .overflow_scroll()
            .border_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT_SM))
            .child(table)
            .into_any_element()
    }

    fn preview_body(&self, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        let mut body =
            dialog::body().child(ui::field::field(t!("import.file"), self.file_row(cx), cx));
        if let Some(Err(reason)) = &self.columns {
            return body.child(ui::message::plain(
                "import-columns-failed",
                Tone::Err,
                t!(
                    "import.columns_failed",
                    table = self.target.table,
                    reason = connect::reason(reason)
                )
                .into(),
                cx,
            ));
        }
        match &self.file {
            Some(Err(FileProblem::NotUtf8)) => {
                let name = file_name(&self.path);
                let converted = match name.rsplit_once('.') {
                    Some((stem, extension)) => format!("{stem}-utf8.{extension}"),
                    None => format!("{name}-utf8"),
                };
                return body
                    .child(ui::message::plain(
                        "import-not-utf8",
                        Tone::Err,
                        t!("import.not_utf8").into(),
                        cx,
                    ))
                    .child(dialog::code(
                        "iconv-command",
                        t!("not_utf8.command", name = name, converted = converted),
                        cx,
                    ));
            }
            Some(Ok(_)) => {}
            _ => return body,
        }
        let guessed =
            matches!(&self.file, Some(Ok(file)) if file.guessed_delimiter == self.delimiter);
        body = body
            .child(ui::field::field(
                t!("import.delimiter"),
                h_flex()
                    .gap(px(10.))
                    .child(self.delimiters(cx))
                    .when(guessed, |row| {
                        row.child(
                            div()
                                .id("import-detected")
                                .test_support()
                                .aria_label(t!("import.detected"))
                                .text_size(px(TEXT_SM))
                                .text_color(color(tokens.fg2))
                                .child(t!("import.detected")),
                        )
                    }),
                cx,
            ))
            .child(ui::field::field_24(
                t!("import.first_row"),
                self.check(cx),
                cx,
            ))
            .child(ui::field::field(
                t!("import.null_text"),
                v_flex()
                    .child(div().w(px(200.)).child(ui::input::input(
                        &self.null_text,
                        "import-null",
                        Size::Regular,
                    )))
                    .child(Self::hint(
                        "import-null-hint",
                        t!("import.null_hint").into(),
                        tokens.fg2,
                    )),
                cx,
            ));
        match &self.preview {
            Some(Err(reason)) => {
                body = body.child(ui::message::plain(
                    "import-preview-failed",
                    Tone::Err,
                    reason.clone().into(),
                    cx,
                ))
            }
            _ => body = body.child(self.preview_table(cx)),
        }
        match self.map() {
            Err(reason) if !reason.is_empty() => {
                body = body.child(ui::message::plain("import-blocked", Tone::Err, reason, cx));
            }
            Err(_) => {}
            Ok(_) => {
                if let Some(Ok(columns)) = &self.columns
                    && let Some(note) =
                        column_note(&self.labels(), &self.choices, columns, &self.target.table)
                {
                    body = body.child(ui::message::rich(
                        "import-columns-note",
                        Tone::Warn,
                        Some(IconName::TriangleAlert),
                        &note,
                        cx,
                    ));
                }
            }
        }
        body
    }

    fn running_body(&self, running: &Running, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        let progress = *running.progress.borrow();
        let share = if running.size == 0 {
            0.
        } else {
            (progress.position as f64 / running.size as f64).clamp(0., 1.)
        };
        let percent = (share * 100.).floor() as u64;
        let sent: SharedString = if progress.rows_sent == 1 {
            t!("import.one_row_sent").into()
        } else {
            t!(
                "import.rows_sent",
                rows = count(progress.rows_sent as usize)
            )
            .into()
        };
        let clock: SharedString =
            crate::transaction::clock(running.started.elapsed().as_secs()).into();
        dialog::body()
            .child(
                h_flex()
                    .gap(px(10.))
                    .child(
                        ui::progress::wide(share as f32, cx)
                            .id("import-progress")
                            .test_support()
                            .aria_label(SharedString::from(format!("{percent}%"))),
                    )
                    .child(
                        div()
                            .text_color(color(tokens.fg2))
                            .child(format!("{percent}%")),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(12.))
                    .text_color(color(tokens.fg2))
                    .child(
                        div()
                            .id("import-sent")
                            .test_support()
                            .aria_label(sent.clone())
                            .child(sent),
                    )
                    .child(clock)
                    .child(div().flex_1())
                    .child(div().truncate().child(file_name(&self.path))),
            )
            .child(
                div()
                    .text_color(color(tokens.fg2))
                    .child(t!("import.nothing_committed")),
            )
    }

    fn done_body(&self, done: &Done, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        let time = result::time(done.elapsed);
        let text: SharedString = if done.rows == 1 {
            t!("import.done_one", table = self.target.table, time = time).into()
        } else {
            t!(
                "import.done",
                rows = count(done.rows as usize),
                table = self.target.table,
                time = time
            )
            .into()
        };
        let skipped: Option<SharedString> = match done.skipped.len() {
            0 => None,
            1 => Some(
                t!(
                    "import.skipped_columns_one",
                    names = done.skipped.join(", ")
                )
                .into(),
            ),
            n => Some(
                t!(
                    "import.skipped_columns",
                    count = n,
                    names = done.skipped.join(", ")
                )
                .into(),
            ),
        };
        dialog::body()
            .child(ui::message::with_fix(
                "import-done",
                Tone::Ok,
                Some(IconName::CircleCheck),
                text,
                None,
                None,
                cx,
            ))
            .children(skipped.map(|skipped| {
                div()
                    .id("import-skipped")
                    .test_support()
                    .aria_label(skipped.clone())
                    .text_color(color(tokens.fg2))
                    .child(skipped)
            }))
    }

    fn failed_body(&self, failed: &Failed, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        let mono = crate::theme::code_font(cx);
        let mut pairs = v_flex().gap(px(4.));
        for (ix, (label, value)) in failed.rows.iter().enumerate() {
            pairs = pairs.child(
                h_flex()
                    .items_start()
                    .gap(px(12.))
                    .child(
                        div()
                            .w(px(64.))
                            .flex_none()
                            .text_color(color(tokens.fg2))
                            .child(label.clone()),
                    )
                    .child(
                        div()
                            .id(("import-error", ix))
                            .test_support()
                            .aria_label(value.clone())
                            .flex_1()
                            .min_w_0()
                            .when(ix == 2 && failed.rows.len() == 4, |this| {
                                this.font_family(mono.clone())
                            })
                            .child(value.clone()),
                    ),
            );
        }
        dialog::body()
            .child(ui::message::with_fix(
                "import-failed",
                Tone::Err,
                Some(IconName::CircleX),
                failed.headline.clone(),
                None,
                None,
                cx,
            ))
            .when(!failed.rows.is_empty(), |body| body.child(pairs))
    }

    fn cancelled_body(&self, rows: u64, cx: &mut Context<Self>) -> Div {
        let table = &self.target.table;
        let text: SharedString = match rows {
            0 => t!("import.cancelled_none", table = table),
            1 => t!("import.cancelled_one", table = table),
            rows => t!(
                "import.cancelled",
                rows = count(rows as usize),
                table = table
            ),
        }
        .into();
        dialog::body().child(ui::message::plain("import-cancelled", Tone::Warn, text, cx))
    }
}

/// `84.2 MB`, as History writes sizes.
fn size_text(bytes: u64) -> String {
    const MB: f64 = 1024. * 1024.;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

impl Render for ImportDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _doing = watchdog::doing("render the import dialog");
        let preview = matches!(self.stage, Stage::Preview);
        let subtitle: SharedString = {
            let place = t!(
                "import.subtitle",
                connection = self.target.saved.name,
                namespace = self.target.namespace,
                table = self.target.table
            );
            if preview {
                format!("{place}. {}", t!("import.one_transaction")).into()
            } else {
                place.into()
            }
        };
        let (body, footer) = match &self.stage {
            Stage::Preview => {
                let ready = self.map().is_ok()
                    && matches!(self.preview, Some(Ok(_)))
                    && matches!(self.file, Some(Ok(_)));
                (
                    self.preview_body(cx),
                    dialog::footer(cx)
                        .child(div().flex_1())
                        .child(
                            ui::button::button(
                                "import-dismiss",
                                None,
                                t!("dialog.cancel"),
                                Look::Plain,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                        )
                        .child(ui::button::off(
                            ui::button::button(
                                "import-confirm",
                                None,
                                t!("import.import"),
                                Look::Primary,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, window, cx| this.import(window, cx))),
                            !ready,
                        )),
                )
            }
            Stage::Running(running) => {
                let label = if running.cancelling {
                    t!("import.cancelling")
                } else {
                    t!("import.cancel_import")
                };
                (
                    self.running_body(running, cx),
                    dialog::footer(cx)
                        .child(div().flex_1())
                        .child(ui::button::off(
                            ui::button::button("import-cancel", None, label, Look::Plain, cx)
                                .track_focus(&self.main_focus)
                                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                            running.cancelling,
                        )),
                )
            }
            Stage::Done(done) => (
                self.done_body(done, cx),
                dialog::footer(cx)
                    .child(div().flex_1())
                    .child(
                        ui::button::button(
                            "import-select-rows",
                            None,
                            t!("import.select_rows"),
                            Look::Plain,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.select_rows(cx))),
                    )
                    .child(
                        ui::button::button(
                            "import-done-button",
                            None,
                            t!("import.done_button"),
                            Look::Primary,
                            cx,
                        )
                        .track_focus(&self.main_focus)
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    ),
            ),
            Stage::Failed(failed) => (
                self.failed_body(failed, cx),
                dialog::footer(cx)
                    .child(
                        ui::button::button(
                            "import-copy-error",
                            Some(IconName::Copy),
                            t!("import.copy_error"),
                            Look::Plain,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.copy_error(cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        ui::button::button("import-back", None, t!("import.back"), Look::Plain, cx)
                            .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
                    )
                    .child(
                        ui::button::button(
                            "import-close",
                            None,
                            t!("import.close"),
                            Look::Primary,
                            cx,
                        )
                        .track_focus(&self.main_focus)
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    ),
            ),
            Stage::Cancelled { rows } => (
                self.cancelled_body(*rows, cx),
                dialog::footer(cx)
                    .child(div().flex_1())
                    .child(
                        ui::button::button("import-back", None, t!("import.back"), Look::Plain, cx)
                            .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
                    )
                    .child(
                        ui::button::button(
                            "import-close",
                            None,
                            t!("import.close"),
                            Look::Primary,
                            cx,
                        )
                        .track_focus(&self.main_focus)
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    ),
            ),
        };
        let width = if preview { PREVIEW_WIDTH } else { RESULT_WIDTH };
        let title: SharedString = t!("import.title", table = self.target.table).into();
        dialog::panel("import-dialog-panel", width, cx)
            .max_h(dialog::max_height(window, cx))
            .key_context(dialog::CONTEXT)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .test_support()
            .child(
                dialog::heading()
                    .child(title.clone())
                    .id("import-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(
                dialog::explanation(subtitle.clone(), cx)
                    .id("import-subtitle")
                    .test_support()
                    .aria_label(subtitle),
            )
            .child(dialog::scrolling("import-fields", &self.fields, body))
            .child(footer)
            .focus_trap("import-dialog", &self.focus)
    }
}

#[cfg(test)]
mod tests {
    use qd_core::ColumnInfo;

    use super::{COLUMN_MIN, LINE_WIDTH, PREVIEW_INSIDE, column_note, column_width, size_text};

    fn column(name: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.to_owned(),
            type_name: "text".to_owned(),
            nullable: true,
            default: None,
            comment: None,
            primary_key: false,
            ..ColumnInfo::default()
        }
    }

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn the_note_says_what_the_map_leaves_out() {
        let columns = [column("id"), column("status"), column("updated_at")];
        let labels = strings(&["id", "status", "note"]);
        let choices = vec![Some("id".to_owned()), Some("status".to_owned()), None];
        assert_eq!(
            column_note(&labels, &choices, &columns, "orders").as_deref(),
            Some(
                "**note** is not a column of orders, so it is skipped. **updated_at** is not in \
                 the file and gets its default."
            )
        );
    }

    #[test]
    fn the_note_counts_names_and_tells_a_chosen_skip() {
        let columns = [column("id"), column("status"), column("a"), column("b")];
        let labels = strings(&["ID", "Status", "x", "y", "a", "b"]);
        let choices = vec![
            Some("id".to_owned()),
            None,
            None,
            None,
            Some("a".to_owned()),
            Some("b".to_owned()),
        ];
        assert_eq!(
            column_note(&labels, &choices, &columns, "t").as_deref(),
            Some("**x**, **y** are not columns of t, so they are skipped. **Status** is skipped.")
        );
        let few = [
            column("id"),
            column("status"),
            column("a"),
            column("b"),
            column("c"),
            column("d"),
        ];
        let all = [
            Some("id".to_owned()),
            Some("status".to_owned()),
            Some("a".to_owned()),
            Some("b".to_owned()),
        ];
        assert_eq!(
            column_note(&strings(&["id", "status", "a", "b"]), &all, &few[..4], "t"),
            None
        );
        assert_eq!(
            column_note(&strings(&["id"]), &[Some("id".to_owned())], &few, "t").as_deref(),
            Some(
                "**status**, **a**, **b**, **c**, **d** are not in the file and get their defaults."
            )
        );
    }

    #[test]
    fn sizes_read_like_history() {
        assert_eq!(size_text(88_290_000), "84.2 MB");
        assert_eq!(size_text(1), "1 KB");
        assert_eq!(size_text(0), "0 KB");
    }

    #[test]
    fn columns_share_the_preview_until_they_get_narrow() {
        let inside = PREVIEW_INSIDE - LINE_WIDTH;
        assert_eq!(column_width(6), 126.);
        assert!(column_width(6) * 6. <= inside);
        assert_eq!(column_width(1), inside.floor());
        assert_eq!(column_width(0), inside.floor());
        assert_eq!(column_width(7), COLUMN_MIN);
        assert_eq!(column_width(40), COLUMN_MIN);
    }
}
