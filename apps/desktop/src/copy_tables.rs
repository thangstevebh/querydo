//! Copy Tables: the dialog that picks the tables of one schema, the connection and the schema they
//! go to, and checks them there. What runs after it is `copy_run.rs`.

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::{Button as BaseButton, FocusTrapElement as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{Database, DbKind, Namespace, RelationKind};
use qd_engine::{CopyCheck, Loses, Metadata, Side, TablesCopy, TargetState};
use qd_store::{CopyTarget, Environment, SavedConnection};
use rust_i18n::t;
use tokio::runtime::Handle;

use crate::bridge::EngineBridge;
use crate::catalogs::Catalogs;
use crate::connect::{self, CheckFailure};
use crate::connection_dialog::Kind;
use crate::dialog::{self, Confirm, Dismiss};
use crate::environments;
use crate::export::{all_names, some_names};
use crate::export_tables::Start;
use crate::result::count;
use crate::theme::{HIT, ICON_SM, TEXT, TEXT_SM, color, tokens};
use crate::ui::button::Look;
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::tooltip::Tooltip;
use crate::ui::{self, Size, Tone};

const WIDTH: f32 = 600.;
const LIST_HEIGHT: f32 = 214.;
/// In a low window the list gives its room to the fields under it, down to four tables.
const LIST_LEAST: f32 = 96.;
/// A row and the line over it.
const ROW_HEIGHT: f32 = HIT + 1.;
/// With the filter over the list and the count under it.
const TABLES_LEAST: f32 = LIST_LEAST + 54.;
const SCHEMA_WIDTH: f32 = 220.;
const TARGET_WIDTH: f32 = 300.;
/// Connections listed before the menu of Copy to has a filter field.
const TARGETS_BEFORE_FILTER: usize = 10;

/// The connection and tables a menu of the tree opened the dialog with.
pub struct CopySource {
    pub saved: SavedConnection,
    pub metadata: Metadata,
    pub start: Start,
}

/// A connection the dialog offers to copy into: one of the same kind of database, in the order of
/// the tree.
#[derive(Clone)]
pub struct Target {
    pub saved: SavedConnection,
    /// Why tables are never copied into it: its row is off.
    pub refusal: Option<SharedString>,
    pub environment: Option<Environment>,
}

pub struct CopyOpen {
    pub source: CopySource,
    pub targets: Vec<Target>,
    /// Where this source copied last.
    pub last: Option<CopyTarget>,
}

/// A copy the dialog is done with: its tables, checked and planned.
pub struct CopyStart {
    pub source: SavedConnection,
    pub target: SavedConnection,
    pub namespace: String,
    pub into: String,
    pub copy: TablesCopy,
    /// The foreign keys the dialog said new tables will not have, by table and key: the end of
    /// the copy does not say them again.
    pub told: BTreeSet<(String, String)>,
}

pub enum CopyEvent {
    /// [`CopyDialog::take_start`] has what to start.
    Start,
    Closed,
}

enum Listing {
    Reading,
    Failed(SharedString),
    Ready,
}

/// The schemas of the connection chosen in Copy to.
enum Schemas {
    None,
    Reading,
    Failed(SharedString),
    Ready(Vec<Namespace>),
}

#[derive(Clone)]
enum Check {
    None,
    Failed(CheckFailure),
    Done(Arc<CopyCheck>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TableRow {
    name: SharedString,
    /// As the user left it: a table that cannot be copied keeps it, for another target.
    ticked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Which {
    Schema,
    Target,
    Into,
}

/// What the right of a row says, and its tooltip.
struct Trail {
    text: SharedString,
    tip: Option<SharedString>,
    /// The table cannot be copied there: no tick, the row faded.
    blocked: bool,
}

pub struct CopyDialog {
    source: SavedConnection,
    metadata: Metadata,
    runtime: Handle,
    start: Start,
    namespaces: Vec<Namespace>,
    /// `None` until the schemas are read, and when the connection has none.
    schema: Option<String>,
    listing: Listing,
    rows: Vec<TableRow>,
    /// The rows the filter leaves.
    shown: Vec<usize>,
    /// The row the keys are at, among those shown.
    at: Option<usize>,
    filter: Entity<InputState>,
    targets: Vec<Target>,
    target: Option<usize>,
    last: Option<CopyTarget>,
    schemas: Schemas,
    into: Option<String>,
    check: Check,
    /// Copy was pressed, with these tables to copy: the check runs once more first.
    starting: Option<Vec<String>>,
    menu: Option<(Which, Entity<MenuState>)>,
    list: UniformListScrollHandle,
    fields: ScrollHandle,
    list_focus: FocusHandle,
    focus: FocusHandle,
    read_work: Option<Task<()>>,
    schemas_work: Option<Task<()>>,
    /// A new check takes the place of one still running.
    check_work: Option<Task<()>>,
    ready_to_start: Option<CopyStart>,
    _filtering: Subscription,
}

impl EventEmitter<CopyEvent> for CopyDialog {}

impl CopyDialog {
    pub fn new(open: CopyOpen, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let CopyOpen {
            source,
            targets,
            last,
        } = open;
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("copy_tables.filter")));
        let filtering = cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.show_rows(cx);
                cx.notify();
            }
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // The first time it is empty: choosing where tables go is the user's.
        let target = last.as_ref().and_then(|last| {
            targets
                .iter()
                .position(|target| target.saved.id == last.connection && target.refusal.is_none())
        });
        let mut dialog = Self {
            source: source.saved,
            metadata: source.metadata,
            runtime: cx.global::<EngineBridge>().runtime(),
            start: source.start,
            namespaces: Vec::new(),
            schema: None,
            listing: Listing::Reading,
            rows: Vec::new(),
            shown: Vec::new(),
            at: None,
            filter,
            targets,
            target,
            last,
            schemas: Schemas::None,
            into: None,
            check: Check::None,
            starting: None,
            menu: None,
            list: UniformListScrollHandle::new(),
            fields: ScrollHandle::new(),
            list_focus: cx.focus_handle().tab_stop(true),
            focus,
            read_work: None,
            schemas_work: None,
            check_work: None,
            ready_to_start: None,
            _filtering: filtering,
        };
        dialog.read(cx);
        if dialog.target.is_some() {
            dialog.read_schemas(cx);
        }
        dialog
    }

    /// Reads the schemas, and the tables of the one chosen, over the metadata connection: what
    /// the tree read is not read again.
    fn read(&mut self, cx: &mut Context<Self>) {
        self.starting = None;
        self.listing = Listing::Reading;
        self.rows.clear();
        self.shown.clear();
        let opening = connect::connect_metadata(self.source.clone(), self.metadata.clone(), cx);
        let runtime = self.runtime.clone();
        let (metadata, start) = (self.metadata.clone(), self.start.clone());
        let (chosen, name) = (self.schema.clone(), self.source.name.clone());
        self.read_work = Some(cx.spawn(async move |this, cx| {
            let read = match opening.await {
                Err(failure) => Err(not_connected(&name, &failure.reason)),
                Ok(()) => runtime
                    .spawn(read_tables(metadata, start, chosen))
                    .await
                    .unwrap_or_else(|error| Err(error.to_string()))
                    .map_err(|reason| -> SharedString {
                        t!("copy_tables.not_read", reason = connect::reason(reason)).into()
                    }),
            };
            let _ = this.update(cx, |this, cx| {
                match read {
                    Ok((namespaces, schema, rows)) => {
                        this.namespaces = namespaces;
                        this.schema = schema;
                        this.rows = rows;
                        this.listing = Listing::Ready;
                    }
                    Err(problem) => this.listing = Listing::Failed(problem),
                }
                this.show_rows(cx);
                this.choose_into(cx);
            });
        }));
        cx.notify();
    }

    /// The schemas of the connection chosen in Copy to, over its metadata connection.
    fn read_schemas(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.target_saved().cloned() else {
            return;
        };
        self.schemas = Schemas::Reading;
        self.into = None;
        self.drop_check();
        let metadata = Catalogs::of(&target, cx);
        let opening = connect::connect_metadata(target.clone(), metadata.clone(), cx);
        let runtime = self.runtime.clone();
        self.schemas_work = Some(cx.spawn(async move |this, cx| {
            let read = match opening.await {
                Err(failure) => Err(not_connected(&target.name, &failure.reason)),
                Ok(()) => runtime
                    .spawn(async move { metadata.namespaces().await.map(|found| found.to_vec()) })
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(|read| read.map_err(|error| error.to_string()))
                    .map_err(|reason| not_connected(&target.name, &connect::reason(reason))),
            };
            let _ = this.update(cx, |this, cx| {
                this.schemas = match read {
                    Ok(namespaces) => Schemas::Ready(namespaces),
                    Err(problem) => Schemas::Failed(problem),
                };
                this.choose_into(cx);
            });
        }));
        cx.notify();
    }

    fn target_saved(&self) -> Option<&SavedConnection> {
        Some(&self.targets.get(self.target?)?.saved)
    }

    fn same_connection(&self) -> bool {
        self.target_saved()
            .is_some_and(|target| target.id == self.source.id)
    }

    /// The schemas of the target, without the one the tables come from when it is the same
    /// connection.
    fn target_schemas(&self) -> Vec<&Namespace> {
        let Schemas::Ready(namespaces) = &self.schemas else {
            return Vec::new();
        };
        let same = self.same_connection();
        namespaces
            .iter()
            .filter(|namespace| !same || Some(&namespace.name) != self.schema.as_ref())
            .collect()
    }

    /// Keeps the schema chosen when it is still there; else the one this source copied into last,
    /// the source's own name, the target's default, or its first. Then checks.
    fn choose_into(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.listing, Listing::Ready) {
            return cx.notify();
        }
        let choices: Vec<String> = self
            .target_schemas()
            .into_iter()
            .map(|namespace| namespace.name.clone())
            .collect();
        let keep = self.into.clone().filter(|into| choices.contains(into));
        let target = self.target_saved().map(|saved| saved.id);
        let last = self
            .last
            .as_ref()
            .filter(|last| Some(last.connection) == target)
            .map(|last| last.namespace.clone());
        let named = self.schema.clone();
        let default = self
            .target_schemas()
            .into_iter()
            .find(|namespace| namespace.is_default)
            .map(|namespace| namespace.name.clone());
        let into = keep
            .or(last.filter(|last| choices.contains(last)))
            .or(named.filter(|named| choices.contains(named)))
            .or(default)
            .or_else(|| choices.first().cloned());
        if into != self.into || !matches!(self.check, Check::Done(_)) {
            self.into = into;
            self.check(cx);
        }
        cx.notify();
    }

    fn drop_check(&mut self) {
        self.check = Check::None;
        self.check_work = None;
        self.starting = None;
    }

    /// Checks every table of the schema at the target, on connections of its own; a check still
    /// running is dropped.
    fn check(&mut self, cx: &mut Context<Self>) {
        self.drop_check();
        let (Some(schema), Some(target), Some(into)) = (
            self.schema.clone(),
            self.target.and_then(|ix| self.targets.get(ix)).cloned(),
            self.into.clone(),
        ) else {
            return cx.notify();
        };
        if !matches!(self.listing, Listing::Ready) {
            return;
        }
        let refused = target.refusal.as_ref().map(|refusal| refusal.to_string());
        let checking =
            connect::check_copy((&self.source, schema), (&target.saved, into), refused, cx);
        self.check_work = Some(cx.spawn(async move |this, cx| {
            let checked = checking.await;
            let _ = this.update(cx, |this, cx| this.checked(checked, cx));
        }));
        cx.notify();
    }

    /// Copy checks once more; when tables have rows since, the list says so and waits for another
    /// press.
    fn checked(&mut self, checked: Result<CopyCheck, CheckFailure>, cx: &mut Context<Self>) {
        self.check_work = None;
        let pressed = self.starting.take();
        match checked {
            Ok(check) => {
                self.check = Check::Done(Arc::new(check));
                if pressed.is_some_and(|names| names == self.chosen_names()) {
                    self.begin(cx);
                }
            }
            Err(failure) => self.check = Check::Failed(failure),
        }
        cx.notify();
    }

    fn checking(&self) -> bool {
        self.check_work.is_some()
    }

    fn show_rows(&mut self, cx: &App) {
        let pattern = self.filter.read(cx).value().trim().to_lowercase();
        let at = self.at.and_then(|at| self.shown.get(at).copied());
        self.shown = (0..self.rows.len())
            .filter(|&ix| self.rows[ix].name.to_lowercase().contains(&pattern))
            .collect();
        self.at = at.and_then(|at| self.shown.iter().position(|&ix| ix == at));
    }

    fn done_check(&self) -> Option<&CopyCheck> {
        match &self.check {
            Check::Done(check) => Some(check),
            _ => None,
        }
    }

    /// What the check found for the table; `None` before it, or for a table that is gone.
    fn state(&self, name: &str) -> Option<&TargetState> {
        Some(&self.done_check()?.table(name)?.state)
    }

    /// The check ended without the table: dropped since the tree read it.
    fn gone(&self, name: &str) -> bool {
        self.done_check()
            .is_some_and(|check| check.table(name).is_none())
    }

    /// Ticked, and not refused by the check.
    fn copies(&self, row: &TableRow) -> bool {
        row.ticked && !self.gone(&row.name) && self.state(&row.name).is_none_or(TargetState::copies)
    }

    fn chosen(&self) -> Vec<usize> {
        (0..self.rows.len())
            .filter(|&ix| self.copies(&self.rows[ix]))
            .collect()
    }

    fn chosen_names(&self) -> Vec<String> {
        self.chosen()
            .into_iter()
            .map(|ix| self.rows[ix].name.to_string())
            .collect()
    }

    fn toggle(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(&ix) = self.shown.get(at) else {
            return;
        };
        self.at = Some(at);
        if self.trail(&self.rows[ix]).blocked {
            return cx.notify();
        }
        self.starting = None;
        self.rows[ix].ticked ^= true;
        cx.notify();
    }

    /// All and None: the rows shown. All leaves those that cannot be copied as they are.
    fn tick_shown(&mut self, ticked: bool, cx: &mut Context<Self>) {
        self.starting = None;
        for &ix in &self.shown {
            if !ticked || !self.trail(&self.rows[ix]).blocked {
                self.rows[ix].ticked = ticked;
            }
        }
        cx.notify();
    }

    fn choose_schema(&mut self, schema: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        if self.schema.as_ref() == Some(&schema) {
            return;
        }
        // Another schema opens with all its tables ticked, as the dialog does.
        self.start = Start::Default;
        self.schema = Some(schema);
        self.at = None;
        self.drop_check();
        self.filter
            .update(cx, |filter, cx| filter.set_value("", window, cx));
        self.read(cx);
    }

    fn choose_target(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        if self.target == Some(ix) {
            return;
        }
        self.target = Some(ix);
        self.read_schemas(cx);
    }

    fn choose_namespace(&mut self, into: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        if self.into.as_ref() == Some(&into) {
            return;
        }
        self.into = Some(into);
        self.check(cx);
    }

    fn open_menu(&mut self, which: Which, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((open, _)) = &self.menu {
            let again = *open == which;
            self.close_menu(window, cx);
            if again {
                return;
            }
        }
        let menu = match which {
            Which::Schema => {
                let checked = self
                    .namespaces
                    .iter()
                    .position(|namespace| Some(&namespace.name) == self.schema.as_ref());
                ui::menu::open(self.namespaces.len(), checked, window, cx)
            }
            Which::Target => ui::menu::open_filtered(
                self.targets.len() > TARGETS_BEFORE_FILTER,
                self.target,
                window,
                cx,
            ),
            Which::Into => {
                let choices = self.target_schemas();
                let checked = choices
                    .iter()
                    .position(|namespace| Some(&namespace.name) == self.into.as_ref());
                ui::menu::open(choices.len(), checked, window, cx)
            }
        };
        self.menu = Some((which, menu));
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, menu)) = self.menu.take() {
            ui::menu::restore_focus(&menu, window, cx);
            cx.notify();
        }
    }

    fn ready(&self) -> bool {
        self.starting.is_none()
            && !self.checking()
            && matches!(self.listing, Listing::Ready)
            && self.done_check().is_some()
            && !self.chosen().is_empty()
    }

    /// The check runs once more, as rows may have come since.
    fn copy(&mut self, cx: &mut Context<Self>) {
        if !self.ready() {
            return;
        }
        let names = self.chosen_names();
        // The list keeps what the last check found until this one ends.
        let last = self.check.clone();
        self.check(cx);
        self.check = last;
        self.starting = Some(names);
        cx.notify();
    }

    fn begin(&mut self, cx: &mut Context<Self>) {
        let (Some(check), Some(target), Some(namespace), Some(into)) = (
            self.done_check(),
            self.target_saved().cloned(),
            self.schema.clone(),
            self.into.clone(),
        ) else {
            return;
        };
        let names = self.chosen_names();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let copy = check.plan(&names);
        if copy.is_empty() {
            return;
        }
        let told = check
            .missing_keys(&names)
            .into_iter()
            .map(|missing| (missing.table, missing.key))
            .collect();
        self.ready_to_start = Some(CopyStart {
            source: self.source.clone(),
            target,
            namespace,
            into,
            copy,
            told,
        });
        cx.emit(CopyEvent::Start);
    }

    pub fn take_start(&mut self) -> Option<CopyStart> {
        self.ready_to_start.take()
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(CopyEvent::Closed);
    }

    fn target_name(&self) -> String {
        self.target_saved()
            .map(|saved| saved.name.clone())
            .unwrap_or_default()
    }

    fn trail(&self, row: &TableRow) -> Trail {
        let plain = |text: SharedString, tip: Option<SharedString>| Trail {
            text,
            tip,
            blocked: false,
        };
        let blocked = |text: SharedString, tip: Option<SharedString>| Trail {
            text,
            tip,
            blocked: true,
        };
        if self.gone(&row.name) {
            return blocked(t!("copy_tables.gone_since").into(), None);
        }
        let Some(state) = self.state(&row.name) else {
            return plain(SharedString::default(), None);
        };
        match state {
            // An unticked table says nothing, unless it has rows.
            TargetState::New | TargetState::Empty { .. } if !row.ticked => {
                plain(SharedString::default(), None)
            }
            TargetState::New => plain(t!("copy_tables.new_table").into(), None),
            TargetState::Empty {
                left_behind,
                defaulted,
            } => match left_behind.len() + defaulted.len() {
                0 => plain(t!("copy_tables.empty_table").into(), None),
                differ => {
                    let text = match differ {
                        1 => t!("copy_tables.columns_differ_one"),
                        _ => t!("copy_tables.columns_differ", count = count(differ)),
                    };
                    let tip = t!(
                        "copy_tables.differ_tip",
                        parts = differ_parts(left_behind, defaulted)
                    );
                    plain(text.into(), Some(tip.into()))
                }
            },
            TargetState::NoColumnInCommon => blocked(t!("copy_tables.no_column").into(), None),
            TargetState::HasRows => blocked(t!("copy_tables.has_rows").into(), None),
            TargetState::Taken(kind) => blocked(taken(*kind), None),
            TargetState::CannotCreate(reason) => blocked(
                t!("copy_tables.cannot_create").into(),
                Some(capitalized(reason).into()),
            ),
            TargetState::Unreadable(reason) => blocked(
                t!("copy_tables.cannot_read").into(),
                Some(capitalized(reason).into()),
            ),
        }
    }

    fn schema_field(&self, cx: &mut Context<Self>) -> Div {
        let shown: SharedString = self.schema.clone().unwrap_or_default().into();
        let open = matches!(self.menu, Some((Which::Schema, _)));
        let picker = self
            .picker("copy-schema", Which::Schema, open, SCHEMA_WIDTH, cx)
            .accessibility_label(shown.clone())
            .child(ui::picker::value(shown))
            .child(ui::picker::chevron(cx));
        let menu = self
            .menu
            .as_ref()
            .filter(|(which, _)| *which == Which::Schema);
        let menu = menu.map(|(_, state)| {
            let items = self.namespaces.iter().enumerate().map(|(ix, namespace)| {
                let name = namespace.name.clone();
                MenuItem::new(("copy-schema-item", ix), name.clone())
                    .checked(Some(&name) == self.schema.as_ref())
                    .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                        this.choose_schema(name.clone(), window, cx)
                    }))
            });
            let items: Vec<_> = items.collect();
            self.menu_panel("copy-schema-menu", state, SCHEMA_WIDTH, cx)
                .items(items)
        });
        ui::field::field(
            t!("copy_tables.schema"),
            div()
                .relative()
                .w(px(SCHEMA_WIDTH))
                .child(picker)
                .children(menu.map(|menu| ui::menu::below(menu, false))),
            cx,
        )
    }

    fn picker(
        &self,
        id: &'static str,
        which: Which,
        open: bool,
        width: f32,
        cx: &mut Context<Self>,
    ) -> BaseButton {
        ui::picker::picker(
            id,
            Size::Regular,
            open,
            dialog::background(cx),
            ui::listen(cx, move |this: &mut Self, window, cx| {
                this.open_menu(which, window, cx)
            }),
            cx,
        )
        .w(px(width))
    }

    fn menu_panel(
        &self,
        id: &'static str,
        state: &Entity<MenuState>,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Menu {
        Menu::new(
            id,
            state,
            width,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_menu(window, cx)
            }),
        )
        .nothing(|text| t!("menu.no_match", text = text).into())
    }

    /// The environment's dot and short label, as the toolbar shows them.
    fn environment_marks(
        environment: Option<&Environment>,
        id: impl Into<ElementId>,
        cx: &App,
    ) -> (Option<Div>, Option<AnyElement>) {
        match environment {
            Some(environment) => (
                Some(environments::dot(environment.color, 8., cx).flex_none()),
                Some(
                    environments::badge(&environment.label, environment.color, cx)
                        .id(id)
                        .test_support()
                        .aria_label(environment.label.clone())
                        .into_any_element(),
                ),
            ),
            None => (None, None),
        }
    }

    fn target_field(&self, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        let open = matches!(self.menu, Some((Which::Target, _)));
        let target = self.target.and_then(|ix| self.targets.get(ix));
        let label: SharedString = match target {
            Some(target) => target.saved.name.clone().into(),
            None => t!("copy_tables.choose_connection").into(),
        };
        let (dot, badge) = Self::environment_marks(
            target.and_then(|t| t.environment.as_ref()),
            "copy-target-env",
            cx,
        );
        let picker = self
            .picker("copy-target", Which::Target, open, TARGET_WIDTH, cx)
            .accessibility_label(label.clone())
            .children(dot)
            .child(ui::picker::value(label).when(target.is_none(), |value| {
                value.text_color(color(tokens.fg2))
            }))
            .children(badge)
            .child(ui::picker::chevron(cx));
        let menu = self
            .menu
            .as_ref()
            .filter(|(which, _)| *which == Which::Target);
        let menu = menu.map(|(_, state)| {
            let source = self.source.id;
            let items = self.targets.iter().enumerate().map(|(ix, target)| {
                let (dot, badge) = Self::environment_marks(
                    target.environment.as_ref(),
                    ("copy-target-env", ix),
                    cx,
                );
                let detail: Option<SharedString> = match (&target.refusal, target.saved.id) {
                    (Some(refusal), _) => Some(refusal.clone()),
                    (None, id) if id == source => Some(t!("copy_tables.same_connection").into()),
                    _ => product_beside(&target.saved),
                };
                let item = MenuItem::new(("copy-target-item", ix), target.saved.name.clone())
                    .checked(Some(ix) == self.target)
                    .disabled(target.refusal.is_some())
                    .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                        this.choose_target(ix, window, cx)
                    }));
                let item = match dot {
                    Some(dot) => item.lead(dot),
                    None => item,
                };
                let item = match badge {
                    Some(badge) => item.end(badge),
                    None => item,
                };
                match detail {
                    Some(detail) => item.detail(detail),
                    None => item,
                }
            });
            let items: Vec<_> = items.collect();
            let kind = self.source.config.kind;
            let none = self.targets.iter().all(|target| target.refusal.is_some());
            self.menu_panel("copy-target-menu", state, TARGET_WIDTH, cx)
                .items(items)
                .foot("copy-target-note", listed_note(kind, none))
        });
        ui::field::field(
            t!("copy_tables.copy_to"),
            div()
                .relative()
                .w(px(TARGET_WIDTH))
                .child(picker)
                .children(menu.map(|menu| ui::menu::below(menu, false))),
            cx,
        )
    }

    fn target_schema_field(&self, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        let open = matches!(self.menu, Some((Which::Into, _)));
        let reading = matches!(self.schemas, Schemas::Reading);
        // The same connection, and no schema but the one the tables come from.
        let none = matches!(self.schemas, Schemas::Ready(_)) && self.target_schemas().is_empty();
        let shown: SharedString = match (&self.into, none) {
            (Some(into), _) => into.clone().into(),
            (None, true) => t!(
                "copy_tables.no_other_schema",
                connection = self.target_name()
            )
            .into(),
            (None, false) => SharedString::default(),
        };
        let picker = self
            .picker("copy-into", Which::Into, open, SCHEMA_WIDTH, cx)
            .accessibility_label(shown.clone())
            .child(ui::picker::value(shown).when(none, |value| value.text_color(color(tokens.fg2))))
            .child(ui::picker::chevron(cx));
        let picker = match reading {
            true => h_flex()
                .gap(px(8.))
                .child(picker)
                .child(ui::spinner::spinner(cx)),
            false => h_flex().child(picker),
        };
        let menu = self
            .menu
            .as_ref()
            .filter(|(which, _)| *which == Which::Into);
        let menu = menu.map(|(_, state)| {
            let items = self
                .target_schemas()
                .into_iter()
                .enumerate()
                .map(|(ix, namespace)| {
                    let name = namespace.name.clone();
                    MenuItem::new(("copy-into-item", ix), name.clone())
                        .checked(Some(&name) == self.into.as_ref())
                        .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                            this.choose_namespace(name.clone(), window, cx)
                        }))
                });
            let items: Vec<_> = items.collect();
            self.menu_panel("copy-into-menu", state, SCHEMA_WIDTH, cx)
                .items(items)
        });
        ui::field::field(
            t!("copy_tables.into_schema"),
            div()
                .relative()
                .child(picker)
                .children(menu.map(|menu| ui::menu::below(menu, false))),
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
        let focused = self.list_focus.is_focused(window);
        range
            .filter_map(|at| Some((at, &self.rows[*self.shown.get(at)?])))
            .map(|(at, row)| {
                let trail = self.trail(row);
                let ticked = self.copies(row) && !trail.blocked;
                let label: SharedString = match trail.text.as_ref() {
                    "" => row.name.clone(),
                    text => format!("{} {text}", row.name).into(),
                };
                let ink = match trail.blocked {
                    true => tokens.fg2,
                    false => tokens.fg,
                };
                let line = h_flex()
                    .id(("copy-row", at))
                    .test_support()
                    .role(accesskit::Role::CheckBox)
                    .aria_label(label)
                    .aria_toggled(ui::toggle::toggled(ticked))
                    .when_some(trail.tip.clone(), |line, tip| line.aria_description(tip))
                    .w_full()
                    .h(px(ROW_HEIGHT))
                    .px(px(10.))
                    .gap(px(6.))
                    .when(at > 0, |line| line.border_t_1())
                    .border_color(color(tokens.grid))
                    .text_color(color(ink))
                    .when(focused && self.at == Some(at), |line| {
                        line.bg(color(tokens.sel_strong))
                    })
                    .when(!trail.blocked, |line| {
                        line.hover(|style| style.bg(color(tokens.hover)))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(at, cx)))
                    .child(
                        div()
                            .w(px(20.))
                            .flex_none()
                            .when(trail.blocked, |mark| mark.opacity(0.45))
                            .child(ui::toggle::mark(ticked, tokens)),
                    )
                    .child(
                        Icon::new(IconName::Table2)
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
                            .child(trail.text),
                    );
                match trail.tip {
                    Some(tip) => ui::tooltip::around(
                        ("copy-row-tip", at),
                        line,
                        Tooltip::new(("copy-row-tooltip", at), tip).max_width(420.),
                    )
                    .w_full()
                    .into_any_element(),
                    None => line.into_any_element(),
                }
            })
            .collect()
    }

    /// The tables to pick from, or what keeps them from showing.
    fn listing(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let frame = div()
            .id("copy-list")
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
                            .child(ui::spinner::waiting(t!("copy_tables.reading"), cx)),
                    )
                    .into_any_element();
            }
            Listing::Failed(problem) => {
                let retry = retry_button("copy-retry", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.read(cx)));
                return ui::message::with_fix(
                    "copy-failed",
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
                    .child(says("copy-empty", t!("tree.empty").into()))
                    .into_any_element();
            }
            Listing::Ready if self.shown.is_empty() => {
                let pattern = self.filter.read(cx).value().trim().to_owned();
                return frame
                    .child(says(
                        "copy-no-match",
                        t!("menu.no_match", text = pattern).into(),
                    ))
                    .into_any_element();
            }
            Listing::Ready => {}
        }
        let rows = uniform_list(
            "copy-rows",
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
                "copy-filter",
                Size::Small,
                cx,
            )))
            .child(button("copy-all", t!("export_tables.all").into(), true, cx))
            .child(button(
                "copy-none",
                t!("export_tables.none").into(),
                false,
                cx,
            ));
        let counted = matches!(self.listing, Listing::Ready).then(|| {
            let mut text = t!(
                "copy_tables.count",
                ticked = count(self.chosen().len()),
                total = count(self.rows.len())
            )
            .to_string();
            if self.checking() {
                let checking = t!("copy_tables.checking", connection = self.target_name());
                text = format!("{text} · {checking}");
            }
            let text: SharedString = text.into();
            ui::field::hint(text.clone(), cx)
                .mt(px(0.))
                .id("copy-count")
                .test_support()
                .aria_label(text)
        });
        let failed = matches!(self.listing, Listing::Failed(_));
        ui::field::field_column(
            t!("copy_tables.tables"),
            div()
                .gap(px(6.))
                .child(top.flex_none())
                .child(self.listing(cx))
                .children(counted.map(|counted| counted.flex_none())),
            cx,
        )
        .when(!failed, |field| field.min_h(px(TABLES_LEAST)))
    }

    /// The sentences between the fields and the buttons.
    fn messages(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut messages = Vec::new();
        if let Schemas::Failed(problem) = &self.schemas {
            let retry = retry_button("copy-schemas-retry", cx)
                .on_click(cx.listener(|this, _, _, cx| this.read_schemas(cx)));
            messages.push(ui::message::with_fix(
                "copy-schemas-failed",
                Tone::Err,
                None,
                problem.clone(),
                None,
                Some(retry.into_any_element()),
                cx,
            ));
        }
        if let Check::Failed(failure) = &self.check {
            let text = self.check_failure(failure);
            let retry = retry_button("copy-check-retry", cx)
                .on_click(cx.listener(|this, _, _, cx| this.check(cx)));
            messages.push(ui::message::with_fix(
                "copy-check-failed",
                Tone::Err,
                None,
                text,
                None,
                Some(retry.into_any_element()),
                cx,
            ));
        }
        let Some(check) = self.done_check() else {
            return messages;
        };
        let into = self.into.clone().unwrap_or_default();
        // Of one connection, both sides hold these tables: only the schema says which is meant.
        let connection = match self.same_connection() {
            true => into.clone(),
            false => self.target_name(),
        };
        let has_rows: Vec<String> = self
            .rows
            .iter()
            .filter(|row| row.ticked && self.state(&row.name) == Some(&TargetState::HasRows))
            .map(|row| row.name.to_string())
            .collect();
        if !has_rows.is_empty() {
            let every = has_rows.len() == self.rows.len() && self.rows.len() > 1;
            let names = all_names(&has_rows);
            let text = match (every, has_rows.len()) {
                (true, _) => t!("copy_tables.rows_every", connection = connection),
                (false, 1) => t!(
                    "copy_tables.rows_one_named",
                    names = names,
                    connection = connection
                ),
                (false, 2) => t!(
                    "copy_tables.rows_two_named",
                    names = names,
                    connection = connection
                ),
                (false, rows) => t!(
                    "copy_tables.rows_many_named",
                    names = names,
                    connection = connection,
                    count = count(rows)
                ),
            };
            messages.push(ui::message::rich(
                "copy-has-rows",
                Tone::Warn,
                None,
                &text,
                cx,
            ));
        }
        let chosen: Vec<&str> = self
            .chosen()
            .into_iter()
            .map(|ix| self.rows[ix].name.as_ref())
            .collect();
        let differ: Vec<(&str, String)> = chosen
            .iter()
            .filter_map(|name| match self.state(name)? {
                TargetState::Empty {
                    left_behind,
                    defaulted,
                } if !(left_behind.is_empty() && defaulted.is_empty()) => {
                    Some((*name, differ_parts(left_behind, defaulted)))
                }
                _ => None,
            })
            .collect();
        match differ.as_slice() {
            [] => {}
            [(table, parts)] => messages.push(ui::message::rich(
                "copy-differ",
                Tone::Warn,
                None,
                &t!(
                    "copy_tables.differ_one",
                    table = table,
                    connection = connection,
                    parts = parts
                ),
                cx,
            )),
            many => {
                let names: Vec<String> = many.iter().map(|(table, _)| table.to_string()).collect();
                messages.push(ui::message::rich(
                    "copy-differ",
                    Tone::Warn,
                    None,
                    &t!(
                        "copy_tables.differ_many",
                        names = all_names(&names),
                        connection = connection
                    ),
                    cx,
                ));
            }
        }
        for (loses, id, one, many) in [
            (
                Loses::Partitions,
                "copy-partitioned",
                "copy_tables.partitioned_one",
                "copy_tables.partitioned_many",
            ),
            (
                Loses::Versions,
                "copy-versions",
                "copy_tables.versions_one",
                "copy_tables.versions_many",
            ),
        ] {
            let tables: Vec<String> = chosen
                .iter()
                .filter(|name| {
                    check.table(name).is_some_and(|table| {
                        table.state == TargetState::New && table.loses == Some(loses)
                    })
                })
                .map(|name| name.to_string())
                .collect();
            if tables.is_empty() {
                continue;
            }
            let names = all_names(&tables);
            let text = match tables.len() {
                1 => t!(one, names = names, connection = connection),
                _ => t!(many, names = names, connection = connection),
            };
            messages.push(ui::message::rich(id, Tone::Info, None, &text, cx));
        }
        if let Some(note) = check.servers_note() {
            messages.push(ui::message::plain(
                "copy-servers",
                Tone::Warn,
                note.into(),
                cx,
            ));
        }
        let missing = check.missing_keys(&chosen);
        let pointed = |namespace: &str, relation: &str| match namespace == into {
            true => relation.to_owned(),
            false => format!("{namespace}.{relation}"),
        };
        match missing.as_slice() {
            [] => {}
            [key] => messages.push(ui::message::rich(
                "copy-missing-keys",
                Tone::Info,
                None,
                &t!(
                    "copy_tables.missing_key",
                    table = key.table,
                    key = key.key,
                    relation = pointed(&key.namespace, &key.relation),
                    connection = connection
                ),
                cx,
            )),
            keys => {
                let names: Vec<String> = keys
                    .iter()
                    .map(|key| format!("{} ({})", key.key, key.table))
                    .collect();
                messages.push(ui::message::rich(
                    "copy-missing-keys",
                    Tone::Info,
                    None,
                    &t!(
                        "copy_tables.missing_keys",
                        count = count(keys.len()),
                        connection = connection,
                        names = some_names(&names)
                    ),
                    cx,
                ));
            }
        }
        if chosen.len() > 1 {
            let target = self
                .target_saved()
                .and_then(|target| target.config.kind.sql());
            messages.push(ui::message::plain(
                "copy-own-moment",
                Tone::Info,
                own_moment(target),
                cx,
            ));
        }
        messages
    }

    fn check_failure(&self, failure: &CheckFailure) -> SharedString {
        let name = match failure.side {
            Some(Side::From) => self.source.name.clone(),
            _ => self.target_name(),
        };
        match failure.connect {
            true => not_connected(&name, &failure.reason),
            false => t!(
                "copy_tables.not_checked",
                connection = name,
                reason = failure.reason
            )
            .into(),
        }
    }
}

fn retry_button(id: &'static str, cx: &mut App) -> BaseButton {
    ui::button::on_body(
        ui::button::small_button(
            id,
            None,
            t!("tree.retry"),
            Look::Plain,
            dialog::background(cx),
            cx,
        ),
        cx,
    )
}

fn not_connected(connection: &str, reason: &str) -> SharedString {
    t!(
        "copy_tables.not_connected",
        connection = connection,
        reason = reason
    )
    .into()
}

/// The product beside a connection's name, where connections of one kind can be of two.
fn product_beside(saved: &SavedConnection) -> Option<SharedString> {
    (saved.config.kind.products().len() > 1).then(|| Kind::of(saved).name())
}

/// Which connections Copy to lists; `none`: tables can go to none of them.
fn listed_note(kind: Database, none: bool) -> SharedString {
    match none {
        true => t!("copy_tables.no_other", kind = kind.name()),
        false => t!(
            "copy_tables.only_kind",
            kind = kind.products().join(" and ")
        ),
    }
    .into()
}

fn own_moment(target: Option<DbKind>) -> SharedString {
    match target.is_none_or(|kind| kind.capabilities().parallel_writes) {
        true => t!("copy_tables.own_moment"),
        false => t!("copy_tables.own_moment_one"),
    }
    .into()
}

fn taken(kind: RelationKind) -> SharedString {
    match kind {
        RelationKind::View => t!("copy_tables.view_named"),
        RelationKind::MaterializedView => t!("copy_tables.materialized_view_named"),
        RelationKind::ForeignTable => t!("copy_tables.foreign_table_named"),
        RelationKind::Table => t!("copy_tables.table_named"),
    }
    .into()
}

/// `note is not there, so its values stay behind; currency is only there and takes its default`
fn differ_parts(left_behind: &[String], defaulted: &[String]) -> String {
    let mut parts = Vec::new();
    let names = |columns: &[String]| all_names(columns);
    match left_behind.len() {
        0 => {}
        1 => parts.push(t!("copy_tables.left_one", names = names(left_behind)).to_string()),
        _ => parts.push(t!("copy_tables.left_many", names = names(left_behind)).to_string()),
    }
    match defaulted.len() {
        0 => {}
        1 => parts.push(t!("copy_tables.defaulted_one", names = names(defaulted)).to_string()),
        _ => parts.push(t!("copy_tables.defaulted_many", names = names(defaulted)).to_string()),
    }
    parts.join("; ")
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// The schemas, the one shown, and its tables. `chosen`: the one picked in the dialog.
async fn read_tables(
    metadata: Metadata,
    start: Start,
    chosen: Option<String>,
) -> Result<(Vec<Namespace>, Option<String>, Vec<TableRow>), String> {
    let text = |error: qd_core::Error| error.to_string();
    let namespaces = metadata.namespaces().await.map_err(text)?.to_vec();
    let schema = chosen.or_else(|| match &start {
        Start::Schema(name) | Start::Table(name, _) => Some(name.clone()),
        Start::Default => namespaces
            .iter()
            .find(|namespace| namespace.is_default)
            .or(namespaces.first())
            .map(|namespace| namespace.name.clone()),
    });
    let mut rows = Vec::new();
    if let Some(namespace) = &schema {
        let relations = metadata.relations(namespace).await.map_err(text)?;
        // Only tables: a view holds no rows of its own.
        rows.extend(
            relations
                .iter()
                .filter(|relation| relation.kind == RelationKind::Table)
                .map(|relation| TableRow {
                    name: relation.name.clone().into(),
                    ticked: match &start {
                        Start::Table(_, table) => *table == relation.name,
                        Start::Schema(_) | Start::Default => true,
                    },
                }),
        );
    }
    rows.sort_by_cached_key(|row| (row.name.to_lowercase(), row.name.clone()));
    Ok((namespaces, schema, rows))
}

impl Render for CopyDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let messages = self.messages(cx);
        let chosen = self.chosen().len();
        let subtitle = t!("export_tables.subtitle", connection = self.source.name);

        // A low window scrolls the messages away before the list: up to five of them can show.
        let fields = dialog::body()
            .id("copy-fields")
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.fields)
            .child(self.schema_field(cx).flex_none())
            .child(self.target_field(cx).flex_none())
            .child(self.target_schema_field(cx).flex_none())
            .child(self.tables_field(cx))
            .when(!messages.is_empty(), |body| {
                body.child(
                    gpui_kit::component::v_flex()
                        .flex_none()
                        .gap(px(10.))
                        .children(messages),
                )
            });
        let label = match (self.done_check().is_some(), chosen) {
            (false, _) | (true, 0) => t!("copy_tables.copy_none"),
            (true, 1) => t!("copy_tables.copy_one"),
            (true, tables) => t!("copy_tables.copy", count = count(tables)),
        };
        let footer = dialog::footer(cx)
            .flex_none()
            .child(div().flex_1())
            .child(
                ui::button::button("copy-dismiss", None, t!("dialog.cancel"), Look::Plain, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            )
            .child(ui::button::off(
                ui::button::button("copy-confirm", None, label, Look::Primary, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                !self.ready(),
            ));

        dialog::panel("copy-dialog-panel", WIDTH, cx)
            .max_h(dialog::max_height(window, cx))
            .key_context(dialog::CONTEXT)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                if this.menu.is_some() {
                    return this.close_menu(window, cx);
                }
                this.copy(cx)
            }))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                if this.menu.is_some() {
                    return this.close_menu(window, cx);
                }
                this.close(cx)
            }))
            .test_support()
            .text_size(px(TEXT))
            .child(dialog::heading().flex_none().child(t!("copy_tables.title")))
            .child(dialog::rich_explanation("copy-subtitle", &subtitle, cx))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .child(fields)
                    .vertical_scrollbar(&self.fields),
            )
            .child(footer)
            .focus_trap("copy-dialog", &self.focus)
    }
}

#[cfg(test)]
mod tests {
    use qd_core::DbKind;

    use super::{capitalized, differ_parts, listed_note, own_moment};

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn the_columns_that_differ_are_named() {
        assert_eq!(
            differ_parts(&names(&["note"]), &names(&["currency"])),
            "note is not there, so its values stay behind; currency is only there and takes \
             its default"
        );
        assert_eq!(
            differ_parts(&names(&["a", "b"]), &[]),
            "a and b are not there, so their values stay behind"
        );
        assert_eq!(
            differ_parts(&[], &names(&["a", "b", "c", "d"])),
            "a, b, c and 1 more are only there and take their default"
        );
        assert_eq!(capitalized("value too long"), "Value too long");
        assert_eq!(capitalized(""), "");
    }

    #[test]
    fn what_it_says_of_each_database() {
        let mut said = String::new();
        for kind in DbKind::ALL {
            said.push_str(&format!(
                "{kind:?}\n  {}\n  {}\n  {}\n",
                listed_note(kind.into(), false),
                listed_note(kind.into(), true),
                own_moment(Some(kind)),
            ));
        }
        insta::assert_snapshot!(said);
    }
}
