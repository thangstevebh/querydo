//! Export Tables: the dialog that picks the tables of a connection, the folder and the format. What
//! runs after it is `tables_run.rs`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::num::NonZeroUsize;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{ColumnInfo, DbKind, Namespace, RelationKind};
use qd_engine::Metadata;
use qd_export::{FileOptions, InsertOptions, TableFile, existing_files, table_file_names};
use qd_sql::TableQuery;
use qd_store::{ExportChoices, ExportFormat, SavedConnection};
use rust_i18n::t;
use tokio::runtime::Handle;

use crate::bridge::EngineBridge;
use crate::connect;
use crate::dialog::{self, Confirm, Dismiss};
use crate::export::{self, Claim, InsertTable, display_name};
use crate::export_form::{Field, Form, WithForm, file_options, problem_of};
use crate::file_panel;
use crate::result::count;
use crate::theme::{HIT, ICON_SM, TEXT, TEXT_SM, color, tokens};
use crate::ui::button::Look;
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::{self, Size, Tone};

const WIDTH: f32 = 600.;
const LIST_HEIGHT: f32 = 214.;
/// In a low window the list gives its room to the fields under it, down to four tables.
const LIST_LEAST: f32 = 96.;
/// A row and the line over it.
const ROW_HEIGHT: f32 = HIT + 1.;
/// With the filter over the list and the count under it.
const TABLES_LEAST: f32 = LIST_LEAST + 54.;

/// The tables ticked when the dialog opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// Those of the default schema, or of the first.
    Default,
    Schema(String),
    Table(String, String),
}

pub struct TablesTarget {
    pub saved: SavedConnection,
    pub metadata: Metadata,
    pub start: Start,
    /// Where the last export of this connection went.
    pub folder: Option<PathBuf>,
}

/// An export the dialog is done with: what to write, with the files claimed.
pub struct TablesStart {
    pub saved: SavedConnection,
    pub choices: ExportChoices,
    pub folder: PathBuf,
    /// As the list shows them.
    pub names: Vec<SharedString>,
    pub tables: Vec<TableQuery>,
    pub files: Vec<TableFile>,
    pub claims: Vec<Claim>,
}

pub enum TablesEvent {
    /// [`TablesDialog::take_start`] has what to start.
    Start,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Schema {
    All,
    One(String),
}

enum Listing {
    Reading,
    Failed(SharedString),
    Ready,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TableRow {
    namespace: String,
    relation: String,
    kind: RelationKind,
    /// `orders`, or `sales.orders` among those of every schema.
    name: SharedString,
    ticked: bool,
    /// What it is exported to, while ticked.
    file: Option<PathBuf>,
    /// Has a MySQL `FLOAT` that goes out in 6 digits; read only when Exact FLOAT values is off.
    floats: bool,
}

impl TableRow {
    fn is_view(&self) -> bool {
        matches!(
            self.kind,
            RelationKind::View | RelationKind::MaterializedView
        )
    }

    fn query(&self) -> TableQuery {
        TableQuery {
            namespace: Some(self.namespace.clone()),
            relation: self.relation.clone(),
            ..TableQuery::default()
        }
    }
}

/// What is on the disk where the files go.
#[derive(Default)]
struct Looked {
    folder_gone: bool,
    /// Files there now that the export replaces; when it splits, all the numbered ones.
    there: Vec<PathBuf>,
}

pub struct TablesDialog {
    saved: SavedConnection,
    metadata: Metadata,
    runtime: Handle,
    start: Start,
    form: Form,
    schemas: Vec<Namespace>,
    /// `None` until the schemas are read.
    schema: Option<Schema>,
    listing: Listing,
    rows: Vec<TableRow>,
    /// The rows the filter leaves.
    shown: Vec<usize>,
    /// The row the keys are at, among those shown.
    at: Option<usize>,
    filter: Entity<InputState>,
    folder: PathBuf,
    /// The folder is the one kept from the last export: when it is gone, Downloads takes its
    /// place.
    folder_kept: bool,
    looked: Looked,
    /// How the files lie, by the last choices without a mistake.
    options: FileOptions,
    /// Why Export did nothing.
    problem: Option<SharedString>,
    /// Export was pressed, and the disk or the columns are read first.
    starting: bool,
    menu: Option<Entity<MenuState>>,
    list: UniformListScrollHandle,
    fields: ScrollHandle,
    list_focus: FocusHandle,
    focus: FocusHandle,
    read_work: Option<Task<()>>,
    look_work: Option<Task<()>>,
    start_work: Option<Task<()>>,
    ready_to_start: Option<TablesStart>,
    folder_work: Option<Task<()>>,
    _filtering: Subscription,
}

impl EventEmitter<TablesEvent> for TablesDialog {}

impl WithForm for TablesDialog {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }

    fn form_changed(&mut self, cx: &mut Context<Self>) {
        self.name_files(cx);
    }
}

/// `Downloads`, else the home folder.
pub fn downloads() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    home.as_ref()
        .map(|home| home.join("Downloads"))
        .filter(|downloads| downloads.is_dir())
        .or(home)
        .unwrap_or_else(|| PathBuf::from("/"))
}

impl TablesDialog {
    pub fn new(
        target: TablesTarget,
        choices: ExportChoices,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let TablesTarget {
            saved,
            metadata,
            start,
            folder,
        } = target;
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("export_tables.filter")));
        let filtering = cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.show_rows(cx);
                cx.notify();
            }
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut dialog = Self {
            form: Form::new(&choices, window, cx),
            options: file_options(&choices),
            saved,
            metadata,
            runtime: cx.global::<EngineBridge>().runtime(),
            start,
            schemas: Vec::new(),
            schema: None,
            listing: Listing::Reading,
            rows: Vec::new(),
            shown: Vec::new(),
            at: None,
            filter,
            folder_kept: folder.is_some(),
            folder: folder.unwrap_or_else(downloads),
            looked: Looked::default(),
            problem: None,
            starting: false,
            menu: None,
            list: UniformListScrollHandle::new(),
            fields: ScrollHandle::new(),
            list_focus: cx.focus_handle().tab_stop(true),
            focus,
            read_work: None,
            look_work: None,
            start_work: None,
            ready_to_start: None,
            folder_work: None,
            _filtering: filtering,
        };
        dialog.read(cx);
        dialog
    }

    /// Reads the schemas, and the tables of the one chosen, over the metadata connection: what
    /// the tree read is not read again.
    fn read(&mut self, cx: &mut Context<Self>) {
        self.take_press_back();
        self.listing = Listing::Reading;
        self.rows.clear();
        self.shown.clear();
        let opening = connect::connect_metadata(self.saved.clone(), self.metadata.clone(), cx);
        let runtime = self.runtime.clone();
        let (metadata, start) = (self.metadata.clone(), self.start.clone());
        let (chosen, name) = (self.schema.clone(), self.saved.name.clone());
        let config = &self.saved.config;
        let floats = config.kind.sql().filter(|_| !config.exact_floats());
        self.read_work = Some(cx.spawn(async move |this, cx| {
            let read = match opening.await {
                Err(failure) => Err(not_connected(&name, &failure.reason)),
                Ok(()) => runtime
                    .spawn(read_tables(metadata, start, chosen, floats))
                    .await
                    .unwrap_or_else(|error| Err(error.to_string()))
                    .map_err(|reason| -> SharedString {
                        t!("export_tables.not_read", reason = connect::reason(reason)).into()
                    }),
            };
            let _ = this.update(cx, |this, cx| {
                match read {
                    Ok((schemas, schema, rows)) => {
                        this.schemas = schemas;
                        this.schema = Some(schema);
                        this.rows = rows;
                        this.listing = Listing::Ready;
                    }
                    Err(problem) => this.listing = Listing::Failed(problem),
                }
                this.show_rows(cx);
                this.name_files(cx);
            });
        }));
        cx.notify();
    }

    fn show_rows(&mut self, cx: &App) {
        let pattern = self.filter.read(cx).value().trim().to_lowercase();
        let at = self.at.and_then(|at| self.shown.get(at).copied());
        self.shown = (0..self.rows.len())
            .filter(|&ix| self.rows[ix].name.to_lowercase().contains(&pattern))
            .collect();
        self.at = at.and_then(|at| self.shown.iter().position(|&ix| ix == at));
    }

    /// The file of each table ticked, then whether the disk has it already.
    fn name_files(&mut self, cx: &mut Context<Self>) {
        self.take_press_back();
        self.problem = None;
        if let Ok(choices) = self.form.choices(cx) {
            self.options = file_options(&choices);
        }
        let every_schema = self.schema == Some(Schema::All);
        let ticked: Vec<usize> = self.ticked();
        let tables: Vec<TableQuery> = ticked
            .iter()
            .map(|&ix| {
                let row = &self.rows[ix];
                match every_schema {
                    // Its schema stays in the name when the tables left are all of one.
                    true => TableQuery {
                        relation: row.name.to_string(),
                        ..TableQuery::default()
                    },
                    false => row.query(),
                }
            })
            .collect();
        for row in &mut self.rows {
            row.file = None;
        }
        let names = table_file_names(&tables, export::extension(self.form.format));
        for (ix, name) in ticked.into_iter().zip(names) {
            self.rows[ix].file = Some(self.folder.join(name));
        }
        self.look(cx);
        cx.notify();
    }

    /// What is read before the export starts was asked for other tables, files or options.
    fn take_press_back(&mut self) {
        self.starting = false;
        self.start_work = None;
    }

    fn ticked(&self) -> Vec<usize> {
        (0..self.rows.len())
            .filter(|&ix| self.rows[ix].ticked)
            .collect()
    }

    fn paths(&self) -> Vec<PathBuf> {
        self.rows
            .iter()
            .filter_map(|row| row.file.clone())
            .collect()
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        let looking = self.looking(cx);
        self.look_work = Some(cx.spawn(async move |this, cx| {
            let looked = looking.await;
            let _ = this.update(cx, |this, cx| this.found(looked, cx));
        }));
    }

    fn looking(&self, cx: &App) -> Task<Looked> {
        let (folder, paths) = (self.folder.clone(), self.paths());
        let options = self.options;
        cx.background_spawn(async move {
            Looked {
                folder_gone: !folder.is_dir(),
                // A folder that cannot be read fails the export, which says why.
                there: existing_files(&paths, options).unwrap_or_default(),
            }
        })
    }

    fn found(&mut self, looked: Looked, cx: &mut Context<Self>) {
        if looked.folder_gone && self.folder_kept {
            self.folder_kept = false;
            self.folder = downloads();
            return self.name_files(cx);
        }
        self.looked = looked;
        cx.notify();
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let chosen = file_panel::choose_folder(Some(self.folder.clone()), cx);
        self.folder_work = Some(cx.spawn(async move |this, cx| {
            if let Some(folder) = chosen.await {
                let _ = this.update(cx, |this, cx| {
                    this.folder = folder;
                    this.folder_kept = false;
                    this.name_files(cx);
                });
            }
        }));
    }

    fn toggle(&mut self, at: usize, cx: &mut Context<Self>) {
        if let Some(&ix) = self.shown.get(at) {
            self.at = Some(at);
            self.rows[ix].ticked ^= true;
            self.name_files(cx);
        }
    }

    /// All and None: the rows shown.
    fn tick_shown(&mut self, ticked: bool, cx: &mut Context<Self>) {
        for &ix in &self.shown {
            self.rows[ix].ticked = ticked;
        }
        self.name_files(cx);
    }

    fn choose_schema(&mut self, schema: Schema, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        if self.schema.as_ref() == Some(&schema) {
            return;
        }
        // Another schema opens with all its tables ticked, as the dialog does.
        self.start = Start::Default;
        self.schema = Some(schema);
        self.at = None;
        self.filter
            .update(cx, |filter, cx| filter.set_value("", window, cx));
        self.read(cx);
    }

    fn open_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            return self.close_menu(window, cx);
        }
        let choices = self.schema_choices();
        let checked = choices
            .iter()
            .position(|choice| Some(choice) == self.schema.as_ref());
        self.menu = Some(ui::menu::open(choices.len(), checked, window, cx));
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.take() {
            ui::menu::restore_focus(&menu, window, cx);
            cx.notify();
        }
    }

    /// All Schemas first, when there is more than one.
    fn schema_choices(&self) -> Vec<Schema> {
        let one = self
            .schemas
            .iter()
            .map(|schema| Schema::One(schema.name.clone()));
        (self.schemas.len() > 1)
            .then_some(Schema::All)
            .into_iter()
            .chain(one)
            .collect()
    }

    fn ready(&self, cx: &App) -> bool {
        !self.starting
            && matches!(self.listing, Listing::Ready)
            && !self.looked.folder_gone
            && self.rows.iter().any(|row| row.ticked)
            && self.form.choices(cx).is_ok()
    }

    /// The disk is looked at once more: a file that came after the warning was drawn is added
    /// to it, and Export is pressed again.
    fn export(&mut self, cx: &mut Context<Self>) {
        let Ok(choices) = self.form.choices(cx) else {
            return;
        };
        if !self.ready(cx) {
            return;
        }
        self.starting = true;
        self.problem = None;
        let looking = self.looking(cx);
        let warned: HashSet<PathBuf> = self.looked.there.iter().cloned().collect();
        let insert = choices.format == ExportFormat::Insert;
        let columns = insert.then(|| self.reading_columns(cx));
        self.start_work = Some(cx.spawn(async move |this, cx| {
            let looked = looking.await;
            let new = looked.folder_gone || looked.there.iter().any(|path| !warned.contains(path));
            if new {
                let _ = this.update(cx, |this, cx| {
                    this.starting = false;
                    this.found(looked, cx);
                });
                return;
            }
            let columns = match columns {
                Some(columns) => columns.await.map(Some),
                None => Ok(None),
            };
            let _ = this.update(cx, |this, cx| {
                this.starting = false;
                match columns {
                    Ok(columns) => this.begin(choices, columns, cx),
                    Err(reason) => {
                        this.problem = Some(reason);
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    /// The columns of the tables ticked, in their order, for what SQL INSERT leaves out.
    fn reading_columns(&self, cx: &App) -> Task<Result<Vec<TableColumns>, SharedString>> {
        let opening = connect::connect_metadata(self.saved.clone(), self.metadata.clone(), cx);
        let metadata = self.metadata.clone();
        let runtime = self.runtime.clone();
        let name = self.saved.name.clone();
        let tables: Vec<(String, String)> = self
            .ticked()
            .into_iter()
            .map(|ix| {
                let row = &self.rows[ix];
                (row.namespace.clone(), row.relation.clone())
            })
            .collect();
        cx.background_executor().spawn(async move {
            opening
                .await
                .map_err(|failure| not_connected(&name, &failure.reason))?;
            runtime
                .spawn(read_columns(metadata, tables))
                .await
                .unwrap_or_else(|error| Err(error.to_string()))
                .map_err(|reason| {
                    t!(
                        "export_tables.columns_failed",
                        reason = connect::reason(reason)
                    )
                    .into()
                })
        })
    }

    fn begin(
        &mut self,
        choices: ExportChoices,
        columns: Option<Vec<TableColumns>>,
        cx: &mut Context<Self>,
    ) {
        let options = file_options(&choices);
        let mut start = TablesStart {
            saved: self.saved.clone(),
            folder: self.folder.clone(),
            names: Vec::new(),
            tables: Vec::new(),
            files: Vec::new(),
            claims: Vec::new(),
            choices,
        };
        let mut columns = columns.into_iter().flatten();
        for row in self.rows.iter().filter(|row| row.ticked) {
            let Some(path) = &row.file else { continue };
            let first = options.file(path, 1);
            let Some(claim) = Claim::take(&first) else {
                let file = display_name(&first);
                self.problem = Some(t!("export_tables.same_file", file = file).into());
                return cx.notify();
            };
            let insert = match start.choices.format {
                ExportFormat::Insert => {
                    let columns = columns.next().flatten();
                    insert_options(row, columns, &start.saved, start.choices.insert_one_row)
                }
                _ => None,
            };
            let format = match export::row_format(&start.choices, insert) {
                Ok(format) => format,
                Err(error) => {
                    self.problem = Some(export::io_text(&error).into());
                    return cx.notify();
                }
            };
            start.names.push(row.name.clone());
            start.tables.push(row.query());
            start.files.push(TableFile {
                path: path.clone(),
                format,
            });
            start.claims.push(claim);
        }
        self.ready_to_start = Some(start);
        cx.emit(TablesEvent::Start);
    }

    pub fn take_start(&mut self) -> Option<TablesStart> {
        self.ready_to_start.take()
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(TablesEvent::Closed);
    }

    fn schema_field(&self, cx: &mut Context<Self>) -> Div {
        let shown: SharedString = match &self.schema {
            Some(Schema::All) => t!("export_tables.all_schemas").into(),
            Some(Schema::One(name)) => name.clone().into(),
            None => SharedString::default(),
        };
        let picker = ui::picker::picker(
            "tables-schema",
            Size::Regular,
            self.menu.is_some(),
            dialog::background(cx),
            ui::listen(cx, |this: &mut Self, window, cx| this.open_menu(window, cx)),
            cx,
        )
        .accessibility_label(shown.clone())
        .w(px(220.))
        .child(ui::picker::value(shown))
        .child(ui::picker::chevron(cx));
        let menu = self.menu.as_ref().map(|state| {
            let items = self
                .schema_choices()
                .into_iter()
                .enumerate()
                .map(|(ix, choice)| {
                    let label: SharedString = match &choice {
                        Schema::All => t!("export_tables.all_schemas").into(),
                        Schema::One(name) => name.clone().into(),
                    };
                    MenuItem::new(("tables-schema-item", ix), label)
                        .checked(Some(&choice) == self.schema.as_ref())
                        .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                            this.choose_schema(choice.clone(), window, cx)
                        }))
                });
            let menu = Menu::new(
                "tables-schema-menu",
                state,
                220.,
                ui::listen(cx, |this: &mut Self, window, cx| {
                    this.close_menu(window, cx)
                }),
            )
            .items(items)
            .nothing(|text| t!("menu.no_match", text = text).into());
            ui::menu::below(menu, false)
        });
        ui::field::field(
            t!("export_tables.schema"),
            div().relative().w(px(220.)).child(picker).children(menu),
            cx,
        )
    }

    fn table_rows(
        &self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let tokens = tokens(cx);
        let options = self.options;
        let there: HashSet<&PathBuf> = self.looked.there.iter().collect();
        let focused = self.list_focus.is_focused(window);
        range
            .filter_map(|at| Some((at, &self.rows[*self.shown.get(at)?])))
            .map(|(at, row)| {
                let trail = match &row.file {
                    Some(path) => {
                        let first = options.file(path, 1);
                        let mut trail = display_name(&first);
                        if options.split_rows.is_some() {
                            trail.push_str(", …");
                        }
                        if there.contains(&first) {
                            trail = t!("export_tables.replaces", file = trail).into();
                        }
                        trail
                    }
                    None => match row.kind {
                        RelationKind::Table => String::new(),
                        RelationKind::View => t!("export_tables.view").into(),
                        RelationKind::MaterializedView => {
                            t!("export_tables.materialized_view").into()
                        }
                        RelationKind::ForeignTable => t!("export_tables.foreign_table").into(),
                    },
                };
                let label = match trail.as_str() {
                    "" => row.name.clone(),
                    trail => format!("{} {trail}", row.name).into(),
                };
                let icon = match row.is_view() {
                    true => IconName::Eye,
                    false => IconName::Table2,
                };
                h_flex()
                    .id(("tables-row", at))
                    .test_support()
                    .role(accesskit::Role::CheckBox)
                    .aria_label(label)
                    .aria_toggled(ui::toggle::toggled(row.ticked))
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .px(px(10.))
                    .gap(px(6.))
                    .when(at > 0, |line| line.border_t_1())
                    .border_color(color(tokens.grid))
                    .when(focused && self.at == Some(at), |line| {
                        line.bg(color(tokens.sel_strong))
                    })
                    .hover(|style| style.bg(color(tokens.hover)))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(at, cx)))
                    .child(
                        div()
                            .w(px(20.))
                            .flex_none()
                            .child(ui::toggle::mark(row.ticked, tokens)),
                    )
                    .child(
                        Icon::new(icon)
                            .size(px(ICON_SM))
                            .flex_none()
                            .text_color(color(tokens.fg2)),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(row.name.clone()))
                    .child(
                        div()
                            .max_w(px(300.))
                            .truncate()
                            .text_size(px(TEXT_SM))
                            .text_color(color(tokens.fg2))
                            .child(trail),
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// The tables to pick from, or what keeps them from showing.
    fn listing(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let frame = div()
            .id("tables-list")
            .test_support()
            .relative()
            .h(px(LIST_HEIGHT))
            .min_h(px(LIST_LEAST))
            .border_1()
            .border_color(color(tokens.line))
            .bg(color(tokens.bg));
        let says = |id: &'static str, text: SharedString| {
            div()
                .id(id)
                .test_support()
                .aria_label(text.clone())
                .px(px(10.))
                .py(px(4.))
                .text_color(color(tokens.fg2))
                .child(text)
        };
        match &self.listing {
            Listing::Reading => {
                return frame
                    .child(
                        div()
                            .px(px(10.))
                            .py(px(4.))
                            .child(ui::spinner::waiting(t!("export_tables.reading"), cx)),
                    )
                    .into_any_element();
            }
            Listing::Failed(problem) => {
                let retry = ui::button::on_body(
                    ui::button::small_button(
                        "tables-retry",
                        None,
                        t!("tree.retry"),
                        Look::Plain,
                        dialog::background(cx),
                        cx,
                    ),
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.read(cx)));
                return ui::message::with_fix(
                    "tables-failed",
                    Tone::Err,
                    None,
                    problem.clone(),
                    None,
                    Some(retry.into_any_element()),
                    cx,
                );
            }
            Listing::Ready if self.rows.is_empty() => {
                return frame
                    .child(says("tables-empty", t!("tree.empty").into()))
                    .into_any_element();
            }
            Listing::Ready if self.shown.is_empty() => {
                let pattern = self.filter.read(cx).value().trim().to_owned();
                return frame
                    .child(says(
                        "tables-no-match",
                        t!("menu.no_match", text = pattern).into(),
                    ))
                    .into_any_element();
            }
            Listing::Ready => {}
        }
        let rows = uniform_list(
            "tables-rows",
            self.shown.len(),
            cx.processor(|this, range, window, cx| this.table_rows(range, window, cx)),
        )
        .track_scroll(&self.list)
        .size_full();
        let labels = self
            .shown
            .iter()
            .map(|&ix| self.rows[ix].name.clone())
            .collect();
        ui::list::keys(
            frame,
            &self.list_focus,
            dialog::background(cx),
            labels,
            self.at,
            ui::listen_with(cx, |this: &mut Self, at: usize, _, cx| {
                this.at = Some(at);
                this.list.scroll_to_item(at, ScrollStrategy::Nearest);
                cx.notify();
            }),
            cx,
        )
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            if event.keystroke.key == "space"
                && let Some(at) = this.at
            {
                cx.stop_propagation();
                this.toggle(at, cx);
            }
        }))
        .child(rows)
        .vertical_scrollbar(&self.list)
        .into_any_element()
    }

    fn tables_field(&self, cx: &mut Context<Self>) -> Div {
        let button = |id: &'static str,
                      label: SharedString,
                      ticked: bool,
                      cx: &mut Context<Self>| {
            ui::button::on_body(
                ui::button::small_button(id, None, label, Look::Plain, dialog::background(cx), cx),
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.tick_shown(ticked, cx)))
        };
        let top = h_flex()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().child(ui::input::search(
                &self.filter,
                "tables-filter",
                Size::Small,
                cx,
            )))
            .child(button(
                "tables-all",
                t!("export_tables.all").into(),
                true,
                cx,
            ))
            .child(button(
                "tables-none",
                t!("export_tables.none").into(),
                false,
                cx,
            ));
        let counted = matches!(self.listing, Listing::Ready).then(|| {
            let text: SharedString = t!(
                "export_tables.count",
                ticked = count(self.ticked().len()),
                total = count(self.rows.len())
            )
            .into();
            ui::field::hint(text.clone(), cx)
                .mt(px(0.))
                .id("tables-count")
                .test_support()
                .aria_label(text)
        });
        let failed = matches!(self.listing, Listing::Failed(_));
        ui::field::field_column(
            t!("export_tables.tables"),
            div()
                .gap(px(6.))
                .child(top.flex_none())
                .child(self.listing(cx))
                .children(counted.map(|counted| counted.flex_none())),
            cx,
        )
        .when(!failed, |field| field.min_h(px(TABLES_LEAST)))
    }

    fn folder_field(&self, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        let shown: SharedString = connect::home_as_tilde(&self.folder).into();
        let gone = self.looked.folder_gone.then(|| {
            crate::export_form::note(
                "tables-folder-gone",
                t!("export_tables.folder_gone").into(),
                tokens.err,
            )
        });
        let row = h_flex()
            .gap(px(8.))
            .min_w_0()
            .child(
                h_flex()
                    .id("tables-folder")
                    .test_support()
                    .aria_label(shown.clone())
                    .flex_1()
                    .min_w_0()
                    .h(px(28.))
                    .px(px(8.))
                    .bg(color(tokens.bg))
                    .border_1()
                    .border_color(color(if self.looked.folder_gone {
                        tokens.err
                    } else {
                        tokens.edge
                    }))
                    .child(div().truncate().text_ellipsis_start().child(shown)),
            )
            .child(
                ui::button::on_body(
                    ui::button::button("tables-choose", None, t!("import.choose"), Look::Plain, cx),
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.choose_folder(cx))),
            );
        ui::field::field(
            t!("export_tables.folder"),
            v_flex().child(row).children(gone),
            cx,
        )
    }

    /// What the files of the split are called, by the first table ticked.
    fn files_hint(&self) -> Option<SharedString> {
        let options = self.options;
        options.split_rows?;
        let path = self.rows.iter().find_map(|row| row.file.as_ref())?;
        let [first, second] = [1, 2].map(|number| display_name(&options.file(path, number)));
        Some(t!("export_tables.splits", first = first, second = second).into())
    }

    /// The sentences between the fields and the buttons.
    fn messages(&self, cx: &App) -> Vec<AnyElement> {
        let mut messages = Vec::new();
        let ticked = self.ticked();
        if ticked.is_empty() {
            return messages;
        }
        if let Some(text) = replaced_sentence(&self.looked.there, self.options) {
            messages.push(ui::message::plain(
                "tables-replaced",
                Tone::Warn,
                text.into(),
                cx,
            ));
        }
        if ticked.iter().any(|&ix| self.rows[ix].floats) {
            messages.push(ui::message::plain(
                "tables-short-floats",
                Tone::Warn,
                t!("export.short_floats").into(),
                cx,
            ));
        }
        if self.form.format == ExportFormat::Insert {
            messages.push(ui::message::plain(
                "tables-computed",
                Tone::Info,
                t!("export_tables.computed").into(),
                cx,
            ));
        }
        if ticked.len() > 1 {
            messages.push(ui::message::plain(
                "tables-own-moment",
                Tone::Info,
                t!("export_tables.own_moment").into(),
                cx,
            ));
        }
        if let Some(problem) = &self.problem {
            messages.push(ui::message::plain(
                "tables-problem",
                Tone::Err,
                problem.clone(),
                cx,
            ));
        }
        messages
    }
}

fn not_connected(connection: &str, reason: &str) -> SharedString {
    t!(
        "export_tables.not_connected",
        connection = connection,
        reason = reason
    )
    .into()
}

type TableColumns = Option<Arc<Vec<ColumnInfo>>>;

/// Of each table, in their order; `None` for one that is gone.
async fn read_columns(
    metadata: Metadata,
    tables: Vec<(String, String)>,
) -> Result<Vec<TableColumns>, String> {
    let mut found = HashMap::new();
    let schemas: BTreeSet<&String> = tables.iter().map(|(schema, _)| schema).collect();
    for schema in schemas {
        let names: Vec<&str> = tables
            .iter()
            .filter(|(of, _)| of == schema)
            .map(|(_, table)| table.as_str())
            .collect();
        let columns = metadata
            .columns(schema, &names)
            .await
            .map_err(|error| error.to_string())?;
        found.extend(
            columns
                .into_iter()
                .map(|(table, columns)| ((schema, table), columns)),
        );
    }
    Ok(tables
        .iter()
        .map(|(schema, table)| found.get(&(schema, table.clone())).cloned())
        .collect())
}

fn insert_options(
    row: &TableRow,
    columns: TableColumns,
    saved: &SavedConnection,
    one_row: bool,
) -> Option<InsertOptions> {
    let kind = saved.config.kind.sql()?;
    let table = InsertTable {
        schema: Some(row.namespace.clone()),
        table: row.relation.clone(),
    };
    Some(InsertOptions {
        table_columns: columns.map(|columns| columns.to_vec()),
        rows: one_row.then_some(NonZeroUsize::MIN),
        heading: Some(export::heading(&table.shown(kind), &saved.name)),
        ..InsertOptions::new(kind, table.schema, table.table)
    })
}

/// The schemas, the one shown, and its tables. `chosen`: the one picked in the dialog.
/// `floats`: the kind of a connection that reads a `FLOAT` in 6 digits, so the tables' columns
/// are read too.
async fn read_tables(
    metadata: Metadata,
    start: Start,
    chosen: Option<Schema>,
    floats: Option<DbKind>,
) -> Result<(Vec<Namespace>, Schema, Vec<TableRow>), String> {
    let text = |error: qd_core::Error| error.to_string();
    let schemas = metadata.namespaces().await.map_err(text)?.to_vec();
    let schema = chosen
        .or_else(|| match &start {
            Start::Schema(name) | Start::Table(name, _) => Some(Schema::One(name.clone())),
            Start::Default => schemas
                .iter()
                .find(|schema| schema.is_default)
                .or(schemas.first())
                .map(|schema| Schema::One(schema.name.clone())),
        })
        .unwrap_or(Schema::All);
    let read: Vec<&str> = match &schema {
        Schema::All => schemas.iter().map(|schema| schema.name.as_str()).collect(),
        Schema::One(name) => vec![name],
    };
    let mut rows = Vec::new();
    for namespace in read {
        let relations = metadata.relations(namespace).await.map_err(text)?;
        rows.extend(relations.iter().map(|relation| TableRow {
            namespace: namespace.to_owned(),
            relation: relation.name.clone(),
            kind: relation.kind,
            name: match &schema {
                Schema::All => format!("{namespace}.{}", relation.name).into(),
                Schema::One(_) => relation.name.clone().into(),
            },
            ticked: ticked_first(&start, namespace, relation),
            file: None,
            floats: false,
        }));
    }
    if let Some(kind) = floats {
        let tables = rows
            .iter()
            .map(|row| (row.namespace.clone(), row.relation.clone()))
            .collect();
        // Columns not read leave the tables without the warning, not the list without tables.
        if let Ok(columns) = read_columns(metadata, tables).await {
            for (row, columns) in rows.iter_mut().zip(columns) {
                row.floats = columns.is_some_and(|columns| {
                    columns
                        .iter()
                        .any(|column| qd_sql::is_float_type(&column.type_name, kind))
                });
            }
        }
    }
    rows.sort_by_cached_key(|row| (row.is_view(), row.name.to_lowercase(), row.name.clone()));
    Ok((schemas, schema, rows))
}

/// Only plain tables: a view holds no rows of its own, and a foreign table's are elsewhere.
fn ticked_first(start: &Start, namespace: &str, relation: &qd_core::Relation) -> bool {
    match start {
        Start::Table(schema, table) => schema == namespace && *table == relation.name,
        Start::Schema(_) | Start::Default => relation.kind == RelationKind::Table,
    }
}

/// `2 files in this folder will be replaced: customers.csv, orders.csv.`
fn replaced_sentence(there: &[PathBuf], options: FileOptions) -> Option<String> {
    let names = export::display_names(there);
    let shown = export::some_names(&names);
    Some(match (names.len(), options.split_rows) {
        (0, _) => return None,
        (1, None) => t!("export_tables.replaced_one", names = shown).into(),
        (files, None) => t!(
            "export_tables.replaced",
            count = count(files),
            names = shown
        )
        .into(),
        (1, Some(_)) => format!(
            "{} {}",
            t!("export.there_one", file = shown),
            t!("export.replace_numbers")
        ),
        (_, Some(_)) => format!(
            "{} {}",
            t!("export.there", names = export::all_names(&names)),
            t!("export.replace_numbers")
        ),
    })
}

impl Render for TablesDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let problem = self.form.choices(cx).err();
        let problem = problem.as_ref();
        let messages = self.messages(cx);
        let ticked = self.ticked().len();
        let hint = self
            .files_hint()
            .filter(|_| problem_of(problem, Field::SplitRows).is_none());
        let subtitle = t!("export_tables.subtitle", connection = self.saved.name);

        let fields = dialog::body()
            .when(!messages.is_empty(), |body| body.pb_0())
            .id("tables-fields")
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.fields)
            .child(self.schema_field(cx).flex_none())
            .child(self.tables_field(cx))
            .child(self.folder_field(cx).flex_none())
            .child(self.form.format_field(true, cx).flex_none())
            .children(
                self.form
                    .option_fields(problem, None, cx)
                    .into_iter()
                    .map(|field| field.flex_none()),
            )
            .child(self.form.files_field(problem, hint, cx).flex_none());
        let label = match ticked {
            0 => t!("export_tables.export_none"),
            1 => t!("export_tables.export_one"),
            tables => t!("export_tables.export", count = count(tables)),
        };
        let footer = dialog::footer(cx)
            .flex_none()
            .when(self.starting, |footer| {
                footer.child(ui::spinner::waiting(t!("export_tables.starting"), cx))
            })
            .child(div().flex_1())
            .child(
                ui::button::button("tables-dismiss", None, t!("dialog.cancel"), Look::Plain, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            )
            .child(ui::button::off(
                ui::button::button("tables-confirm", None, label, Look::Primary, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.export(cx))),
                !self.ready(cx),
            ));

        dialog::panel("tables-dialog-panel", WIDTH, cx)
            .max_h(dialog::max_height(window, cx))
            .key_context(dialog::CONTEXT)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                if this.menu.is_some() {
                    return this.close_menu(window, cx);
                }
                this.export(cx)
            }))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                if this.menu.is_some() {
                    return this.close_menu(window, cx);
                }
                this.close(cx)
            }))
            .test_support()
            .text_size(px(TEXT))
            .child(
                dialog::heading()
                    .flex_none()
                    .child(t!("export_tables.title")),
            )
            .child(dialog::rich_explanation("tables-subtitle", &subtitle, cx))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .child(fields)
                    .vertical_scrollbar(&self.fields),
            )
            .when(!messages.is_empty(), |panel| {
                panel.child(
                    v_flex()
                        .flex_none()
                        .gap(px(10.))
                        .pt(px(10.))
                        .px(px(20.))
                        .pb(px(16.))
                        .children(messages),
                )
            })
            .child(footer)
            .focus_trap("tables-dialog", &self.focus)
    }
}
