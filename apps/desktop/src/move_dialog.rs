//! Move to Folder…: where the connections or the folder picked go. One dialog for the right-click
//! menu and the Connection menu: a filter, No Folder, the folders as the tree has them, and New
//! Folder.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{InputEvent, InputState, MoveDown, MoveLeft, MoveRight, MoveUp};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_store::{ConnectionFolder, ConnectionId, FolderId};
use rust_i18n::t;

use crate::dialog::{self, Confirm, Dismiss};
use crate::folders;
use crate::sidebar::Connections;
use crate::theme::{HIT, ICON, ICON_SM, TEXT_SM, color, tokens};
use crate::tree::{self, NodeKey};
use crate::ui::button::Look;
use crate::ui::{self, Size, Tone};

const KEYS: &str = "QdDialog QdMoveFolder QdList";
const LIST_HEIGHT: f32 = 200.;
const INDENT: f32 = 16.;

pub enum MoveEvent {
    /// Saved: the tree picks these rows and opens the folders they are in.
    Moved(Vec<NodeKey>),
    Closed,
}

/// What moves, with where each is now.
pub struct Moving {
    pub connections: Vec<(ConnectionId, Option<FolderId>)>,
    pub folders: Vec<FolderId>,
    /// "shop-dev", or "3 connections".
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    NoFolder,
    Folder {
        id: FolderId,
        depth: usize,
        /// `None` without folders inside.
        open: Option<bool>,
        matched: Option<Range<usize>>,
    },
    /// The folder New Folder is naming.
    Draft {
        depth: usize,
    },
    Problem(String),
}

/// New Folder inside the dialog: a row with the name to type, in the folder chosen.
struct Naming {
    parent: Option<FolderId>,
    start: String,
    input: Entity<InputState>,
    problem: Option<String>,
    _subscription: Subscription,
}

pub struct MoveDialog {
    moving: Moving,
    folders: Vec<ConnectionFolder>,
    /// The folders moving and those inside them: nothing moves into them.
    barred: HashSet<FolderId>,
    /// `Some(None)`: No Folder. `None` while nothing is chosen.
    choice: Option<Option<FolderId>>,
    open: HashSet<FolderId>,
    filter: Entity<InputState>,
    pattern: String,
    naming: Option<Naming>,
    rows: Vec<Row>,
    message: Option<SharedString>,
    scroll: ScrollHandle,
    work: Option<Task<()>>,
    focus: FocusHandle,
    _filtering: Subscription,
}

impl EventEmitter<MoveEvent> for MoveDialog {}

impl MoveDialog {
    pub fn new(
        moving: Moving,
        folders: Vec<ConnectionFolder>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let barred = folders::with_inside(&folders, &moving.folders);
        let places: HashSet<Option<FolderId>> = moving
            .connections
            .iter()
            .map(|(_, folder)| *folder)
            .chain(moving.folders.iter().map(|id| {
                folders
                    .iter()
                    .find(|folder| folder.id == *id)
                    .and_then(|folder| folder.parent)
            }))
            .map(|folder| folder.filter(|id| folders.iter().any(|known| known.id == *id)))
            .collect();
        // One place for all: it is chosen first.
        let choice = match places.len() {
            1 => places.into_iter().next(),
            _ => Some(None),
        };
        let mut open = HashSet::new();
        if let Some(Some(chosen)) = choice {
            open.extend(
                folders::path(&folders, chosen)
                    .iter()
                    .filter(|folder| folder.id != chosen)
                    .map(|folder| folder.id),
            );
        }
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("move_folder.filter")));
        let filtering = cx.subscribe(&filter, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.pattern = input.read(cx).value().trim().to_owned();
                this.rebuild();
                this.keep_choice_shown();
                cx.notify();
            }
        });
        filter.update(cx, |filter, cx| filter.focus(window, cx));
        let mut dialog = Self {
            moving,
            folders,
            barred,
            choice,
            open,
            filter,
            pattern: String::new(),
            naming: None,
            rows: Vec::new(),
            message: None,
            scroll: ScrollHandle::new(),
            work: None,
            focus: cx.focus_handle(),
            _filtering: filtering,
        };
        dialog.rebuild();
        dialog.reveal_choice();
        dialog
    }

    fn rebuild(&mut self) {
        let mut children: HashMap<Option<FolderId>, Vec<&ConnectionFolder>> = HashMap::new();
        let known: HashSet<FolderId> = self.folders.iter().map(|folder| folder.id).collect();
        for folder in &self.folders {
            let parent = folder.parent.filter(|parent| known.contains(parent));
            children.entry(parent).or_default().push(folder);
        }
        for list in children.values_mut() {
            list.sort_by_cached_key(|folder| (folder.name.to_lowercase(), folder.id));
        }
        let mut rows = Vec::new();
        if self.pattern.is_empty() {
            rows.push(Row::NoFolder);
            self.place(&children, None, 0, &mut rows);
        } else {
            let shown = self.shown_by_filter();
            self.place_found(&children, None, 0, &shown, &mut rows);
        }
        if let Some(naming) = &self.naming
            && let Some(problem) = &naming.problem
            && let Some(ix) = rows.iter().position(|row| matches!(row, Row::Draft { .. }))
        {
            rows.insert(ix + 1, Row::Problem(problem.clone()));
        }
        self.rows = rows;
    }

    fn place(
        &self,
        children: &HashMap<Option<FolderId>, Vec<&ConnectionFolder>>,
        parent: Option<FolderId>,
        depth: usize,
        rows: &mut Vec<Row>,
    ) {
        let mut draft = self
            .naming
            .as_ref()
            .filter(|naming| naming.parent == parent);
        for folder in children.get(&parent).map_or(&[][..], Vec::as_slice) {
            if draft
                .take_if(|naming| naming.start.to_lowercase() < folder.name.to_lowercase())
                .is_some()
            {
                rows.push(Row::Draft { depth });
            }
            let has_children = children.contains_key(&Some(folder.id))
                || self
                    .naming
                    .as_ref()
                    .is_some_and(|naming| naming.parent == Some(folder.id));
            let open = self.open.contains(&folder.id);
            rows.push(Row::Folder {
                id: folder.id,
                depth,
                open: has_children.then_some(open),
                matched: None,
            });
            if has_children && open {
                self.place(children, Some(folder.id), depth + 1, rows);
            }
        }
        if draft.is_some() {
            rows.push(Row::Draft { depth });
        }
    }

    /// The folders whose name has the text typed, and those around them.
    fn shown_by_filter(&self) -> HashSet<FolderId> {
        let mut shown = HashSet::new();
        for folder in &self.folders {
            if tree::find(&folder.name, &self.pattern).is_some() {
                shown.extend(
                    folders::path(&self.folders, folder.id)
                        .iter()
                        .map(|folder| folder.id),
                );
            }
        }
        shown
    }

    fn place_found(
        &self,
        children: &HashMap<Option<FolderId>, Vec<&ConnectionFolder>>,
        parent: Option<FolderId>,
        depth: usize,
        shown: &HashSet<FolderId>,
        rows: &mut Vec<Row>,
    ) {
        for folder in children.get(&parent).map_or(&[][..], Vec::as_slice) {
            if !shown.contains(&folder.id) {
                continue;
            }
            let inside = children
                .get(&Some(folder.id))
                .is_some_and(|list| list.iter().any(|child| shown.contains(&child.id)));
            rows.push(Row::Folder {
                id: folder.id,
                depth,
                open: inside.then_some(true),
                matched: tree::find(&folder.name, &self.pattern),
            });
            self.place_found(children, Some(folder.id), depth + 1, shown, rows);
        }
    }

    fn folder(&self, id: FolderId) -> Option<&ConnectionFolder> {
        self.folders.iter().find(|folder| folder.id == id)
    }

    fn choosable(&self, row: &Row) -> Option<Option<FolderId>> {
        match row {
            Row::NoFolder => Some(None),
            Row::Folder { id, .. } if !self.barred.contains(id) => Some(Some(*id)),
            _ => None,
        }
    }

    fn chosen_row(&self) -> Option<usize> {
        let choice = self.choice?;
        self.rows
            .iter()
            .position(|row| self.choosable(row) == Some(choice))
    }

    /// The folders around the choice open, so its row shows.
    fn reveal_choice(&mut self) {
        if let Some(Some(chosen)) = self.choice {
            let around: Vec<FolderId> = folders::path(&self.folders, chosen)
                .iter()
                .filter(|folder| folder.id != chosen)
                .map(|folder| folder.id)
                .collect();
            self.open.extend(around);
            self.rebuild();
        }
        if let Some(ix) = self.chosen_row() {
            self.scroll.scroll_to_item(ix);
        }
    }

    /// A filter that hides the choice moves it to the first folder it shows.
    fn keep_choice_shown(&mut self) {
        if self.chosen_row().is_none() {
            self.choice = self.rows.iter().find_map(|row| self.choosable(row));
        }
        if let Some(ix) = self.chosen_row() {
            self.scroll.scroll_to_item(ix);
        }
    }

    fn choose(&mut self, choice: Option<FolderId>, cx: &mut Context<Self>) {
        self.choice = Some(choice);
        self.message = None;
        if let Some(ix) = self.chosen_row() {
            self.scroll.scroll_to_item(ix);
        }
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let choices: Vec<Option<FolderId>> = self
            .rows
            .iter()
            .filter_map(|row| self.choosable(row))
            .collect();
        if choices.is_empty() {
            return;
        }
        let at = self
            .choice
            .and_then(|choice| choices.iter().position(|listed| *listed == choice));
        let next = match (at, by) {
            (None, _) => 0,
            (Some(_), isize::MIN) => 0,
            (Some(_), isize::MAX) => choices.len() - 1,
            (Some(at), by) => at.saturating_add_signed(by).min(choices.len() - 1),
        };
        self.choose(choices[next], cx);
    }

    /// `→` and `←` with nothing typed: the chosen folder opens or closes.
    fn open_chosen(&mut self, open: bool, cx: &mut Context<Self>) -> bool {
        if !self.pattern.is_empty() {
            return false;
        }
        let Some(Some(chosen)) = self.choice else {
            return false;
        };
        let has_children = self
            .rows
            .iter()
            .any(|row| matches!(row, Row::Folder { id, open: Some(_), .. } if *id == chosen));
        if !has_children {
            return false;
        }
        if open {
            self.open.insert(chosen);
        } else {
            self.open.remove(&chosen);
        }
        self.rebuild();
        cx.notify();
        true
    }

    fn toggle(&mut self, id: FolderId, cx: &mut Context<Self>) {
        if !self.pattern.is_empty() {
            return;
        }
        if !self.open.remove(&id) {
            self.open.insert(id);
        }
        self.rebuild();
        cx.notify();
    }

    /// New Folder: a folder inside the one chosen, at the top with No Folder.
    fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.naming.is_some() || self.work.is_some() {
            return;
        }
        if !self.pattern.is_empty() {
            self.filter
                .update(cx, |filter, cx| filter.set_value("", window, cx));
            self.pattern.clear();
        }
        let parent = self.choice.flatten();
        if let Some(parent) = parent {
            self.open.insert(parent);
        }
        let start = folders::new_name(parent, &self.folders);
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(start.clone())
                .validate(|typed, _| folders::fits(typed))
        });
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.check_name(cx),
                InputEvent::Blur => this.finish_naming(true, window, cx),
                InputEvent::PressEnter { .. } | InputEvent::Focus => {}
            },
        );
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.naming = Some(Naming {
            parent,
            start,
            input,
            problem: None,
            _subscription: subscription,
        });
        self.message = None;
        self.rebuild();
        if let Some(ix) = self
            .rows
            .iter()
            .position(|row| matches!(row, Row::Draft { .. }))
        {
            self.scroll.scroll_to_item(ix);
        }
        cx.notify();
    }

    fn check_name(&mut self, cx: &mut Context<Self>) {
        let Some(naming) = self.naming.as_mut() else {
            return;
        };
        let typed = naming.input.read(cx).value();
        let problem = folders::clean(&typed)
            .and_then(|name| folders::problem(&name, naming.parent, None, &self.folders));
        if naming.problem != problem {
            naming.problem = problem;
            self.rebuild();
            cx.notify();
        }
    }

    /// As in the tree: a name the store would refuse keeps the field open; nothing typed drops the
    /// folder.
    fn finish_naming(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(naming) = &self.naming else {
            return;
        };
        let name = folders::clean(&naming.input.read(cx).value());
        if keep
            && let Some(name) = &name
            && folders::problem(name, naming.parent, None, &self.folders).is_some()
        {
            return self.check_name(cx);
        }
        let Some(naming) = self.naming.take() else {
            return;
        };
        if naming.input.read(cx).focus_handle(cx).is_focused(window) {
            self.filter
                .update(cx, |filter, cx| filter.focus(window, cx));
        }
        self.rebuild();
        cx.notify();
        let (Some(name), true) = (name, keep) else {
            return;
        };
        let Some(store) = cx.try_global::<Connections>().map(|c| c.0.clone()) else {
            return;
        };
        let parent = naming.parent;
        let added = cx
            .background_executor()
            .spawn(async move { store.add_folder(&name, parent) });
        self.work = Some(cx.spawn(async move |this, cx| {
            let added = added.await;
            let _ = this.update(cx, |this, cx| {
                this.work = None;
                match added {
                    Ok(folder) => {
                        let id = folder.id;
                        this.folders.push(folder);
                        this.rebuild();
                        this.choose(Some(id), cx);
                    }
                    Err(error) => {
                        tracing::warn!("cannot save a folder: {error}");
                        this.message = Some(t!("folder.failed", reason = error).into());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Why what moves cannot go to `choice`: a folder of the same name is there.
    fn problem_at(&self, choice: Option<FolderId>) -> Option<String> {
        self.moving.folders.iter().find_map(|id| {
            let folder = self.folder(*id)?;
            if folder.parent == choice {
                return None;
            }
            folders::problem(&folder.name, choice, Some(*id), &self.folders)
        })
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.naming.is_some() {
            return self.finish_naming(true, window, cx);
        }
        self.submit(cx);
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.naming.is_some() {
            return self.finish_naming(false, window, cx);
        }
        cx.emit(MoveEvent::Closed);
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.work.is_some() {
            return;
        }
        let Some(choice) = self.choice else {
            return;
        };
        if choice.is_some_and(|id| self.barred.contains(&id)) {
            return;
        }
        if let Some(problem) = self.problem_at(choice) {
            self.message = Some(problem.into());
            cx.notify();
            return;
        }
        let connections: Vec<(ConnectionId, Option<FolderId>)> = self
            .moving
            .connections
            .iter()
            .filter(|(_, folder)| *folder != choice)
            .map(|(id, _)| (*id, choice))
            .collect();
        let moved_folders: Vec<FolderId> = self
            .moving
            .folders
            .iter()
            .copied()
            .filter(|id| {
                self.folder(*id)
                    .is_some_and(|folder| folder.parent != choice)
            })
            .collect();
        let ids = self.moving.connections.iter().map(|(id, _)| *id);
        let moving_folders = self.moving.folders.iter().copied();
        let select: Vec<NodeKey> = ids
            .map(NodeKey::Connection)
            .chain(moving_folders.map(NodeKey::Folder))
            .collect();
        if connections.is_empty() && moved_folders.is_empty() {
            return cx.emit(MoveEvent::Closed);
        }
        let Some(store) = cx.try_global::<Connections>().map(|c| c.0.clone()) else {
            return;
        };
        let moved = cx.background_executor().spawn(async move {
            if !connections.is_empty() {
                store.move_connections(&connections)?;
            }
            for id in moved_folders {
                store.move_folder(id, choice)?;
            }
            Ok::<_, qd_store::StoreError>(())
        });
        self.work = Some(cx.spawn(async move |this, cx| {
            let moved = moved.await;
            let _ = this.update(cx, |this, cx| {
                this.work = None;
                match moved {
                    Ok(()) => cx.emit(MoveEvent::Moved(select)),
                    Err(error) => {
                        tracing::warn!("cannot move to a folder: {error}");
                        this.message = Some(
                            t!("move_folder.failed", reason = folders::move_error(&error)).into(),
                        );
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    fn render_row(&self, ix: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        match row {
            Row::Problem(text) => {
                let depth = match ix.checked_sub(1).and_then(|before| self.rows.get(before)) {
                    Some(Row::Draft { depth }) => *depth,
                    _ => 0,
                };
                div()
                    .id(("move-folder-problem", ix))
                    .test_support()
                    .aria_label(SharedString::from(text.clone()))
                    .pl(px(depth as f32 * INDENT + HIT + 4.))
                    .pr(px(8.))
                    .pb(px(6.))
                    .text_size(px(TEXT_SM))
                    .line_height(relative(1.45))
                    .text_color(color(tokens.err))
                    .child(text.clone())
                    .into_any_element()
            }
            Row::Draft { depth } => {
                let Some(naming) = &self.naming else {
                    return div().into_any_element();
                };
                let field = ui::input::input(&naming.input, "move-folder-name", Size::Small);
                let field = if naming.problem.is_some() {
                    field.focus_bordered(false).border_color(color(tokens.err))
                } else {
                    field
                };
                h_flex()
                    .id(("move-folder-row", ix))
                    .h(px(24.))
                    .pl(px(*depth as f32 * INDENT))
                    .pr(px(8.))
                    .gap(px(4.))
                    .child(div().flex_none().size(px(HIT)))
                    .child(
                        Icon::new(IconName::Folder)
                            .size(px(ICON))
                            .text_color(color(tokens.fg2)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(field),
                    )
                    .into_any_element()
            }
            Row::NoFolder | Row::Folder { .. } => {
                let choice = self.choosable(row);
                let chosen = choice.is_some() && choice == self.choice;
                let (name, depth, open, matched, icon) = match row {
                    Row::Folder {
                        id,
                        depth,
                        open,
                        matched,
                    } => (
                        SharedString::from(
                            self.folder(*id)
                                .map(|folder| folder.name.clone())
                                .unwrap_or_default(),
                        ),
                        *depth,
                        *open,
                        matched.clone(),
                        Some(if *open == Some(true) {
                            IconName::FolderOpen
                        } else {
                            IconName::Folder
                        }),
                    ),
                    _ => (
                        SharedString::from(t!("move_folder.no_folder")),
                        0,
                        None,
                        None,
                        None,
                    ),
                };
                let folder = match row {
                    Row::Folder { id, .. } => Some(*id),
                    _ => None,
                };
                let text = match matched {
                    Some(range) => StyledText::new(name.clone())
                        .with_highlights([(
                            range,
                            HighlightStyle {
                                background_color: Some(color(tokens.sel_strong)),
                                ..Default::default()
                            },
                        )])
                        .into_any_element(),
                    None => name.clone().into_any_element(),
                };
                h_flex()
                    .id(("move-folder-row", ix))
                    .h(px(24.))
                    .pl(px(depth as f32 * INDENT))
                    .pr(px(8.))
                    .gap(px(4.))
                    .test_support()
                    .aria_label(name)
                    .aria_selected(chosen)
                    .when_some(open, |this, open| this.aria_expanded(open))
                    .when(chosen, |this| this.bg(color(tokens.sel_strong)))
                    .when(choice.is_none(), |this| this.opacity(0.45))
                    .when(choice.is_some() && !chosen, |this| {
                        this.hover(|style| style.bg(color(tokens.hover)))
                    })
                    .when_some(choice, |this, choice| {
                        this.on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                            this.choose(choice, cx);
                            if event.click_count() == 2 {
                                this.submit(cx);
                            }
                        }))
                    })
                    .child(
                        div()
                            .id(("move-folder-toggle", ix))
                            .test_support()
                            .flex_none()
                            .size(px(HIT))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when_some(open.zip(folder), |this, (open, id)| {
                                this.child(
                                    Icon::new(if open {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .size(px(ICON_SM))
                                    .text_color(color(tokens.fg2)),
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle(id, cx);
                                    },
                                ))
                            }),
                    )
                    .child(match icon {
                        Some(icon) => Icon::new(icon)
                            .size(px(ICON))
                            .text_color(color(tokens.fg2))
                            .into_any_element(),
                        None => div().flex_none().size(px(ICON)).into_any_element(),
                    })
                    .child(div().min_w_0().truncate().child(text))
                    .into_any_element()
            }
        }
    }
}

impl Render for MoveDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let working = self.work.is_some();
        let movable = self
            .choice
            .is_some_and(|choice| choice.is_none_or(|id| !self.barred.contains(&id)));
        let rows: Vec<AnyElement> = self
            .rows
            .iter()
            .enumerate()
            .map(|(ix, row)| self.render_row(ix, row, cx))
            .collect();
        let nothing = rows.is_empty().then(|| {
            let text: SharedString = t!("move_folder.nothing", text = self.pattern).into();
            div()
                .id("move-folder-nothing")
                .test_support()
                .aria_label(text.clone())
                .px(px(12.))
                .py(px(8.))
                .text_color(color(tokens.fg2))
                .child(text)
        });
        let list = div()
            .id("move-folder-list")
            .test_support()
            .h(px(LIST_HEIGHT))
            .py(px(4.))
            .border_1()
            .border_color(color(tokens.line))
            .bg(color(tokens.bg))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(rows)
            .children(nothing);
        let message = self.message.clone().map(|text| {
            div().pt(px(10.)).child(ui::message::plain(
                "move-folder-message",
                Tone::Err,
                text,
                cx,
            ))
        });
        let footer = dialog::footer(cx)
            .child(ui::button::off(
                ui::button::button(
                    "move-folder-new",
                    Some(IconName::FolderPlus),
                    t!("move_folder.new_folder"),
                    Look::Plain,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.new_folder(window, cx))),
                working || self.naming.is_some(),
            ))
            .child(div().flex_1())
            .child(
                ui::button::button(
                    "move-folder-cancel",
                    None,
                    t!("dialog.cancel"),
                    Look::Plain,
                    cx,
                )
                .on_click(cx.listener(|_, _, _, cx| cx.emit(MoveEvent::Closed))),
            )
            .child(ui::button::off(
                ui::button::button(
                    "move-folder-move",
                    None,
                    t!("move_folder.move"),
                    Look::Primary,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
                working || !movable,
            ));
        dialog::panel("move-folder-dialog", 420., cx)
            .key_context(KEYS)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .on_action(cx.listener(|this, _: &ui::Up, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &ui::Down, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &ui::First, _, cx| this.step(isize::MIN, cx)))
            .on_action(cx.listener(|this, _: &ui::Last, _, cx| this.step(isize::MAX, cx)))
            // The filter's own ↑ ↓ do nothing on one line; here they move the choice, and with
            // nothing typed ← → close and open the folder chosen.
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if this.filter.focus_handle(cx).contains_focused(window, cx) {
                    this.step(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                if this.filter.focus_handle(cx).contains_focused(window, cx) {
                    this.step(1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveLeft, window, cx| {
                if this.filter.focus_handle(cx).contains_focused(window, cx)
                    && this.open_chosen(false, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveRight, window, cx| {
                if this.filter.focus_handle(cx).contains_focused(window, cx)
                    && this.open_chosen(true, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .test_support()
            .child(dialog::heading().child({
                let title: SharedString = t!("move_folder.title", name = self.moving.title).into();
                div()
                    .id("move-folder-title")
                    .test_support()
                    .aria_label(title.clone())
                    .child(title)
            }))
            .child(
                dialog::body()
                    .child(
                        v_flex()
                            .gap(px(8.))
                            .child(ui::input::search(
                                &self.filter,
                                "move-folder-filter",
                                Size::Regular,
                                cx,
                            ))
                            .child(list),
                    )
                    .children(message),
            )
            .child(footer)
            .focus_trap("move-folder-dialog", &self.focus)
    }
}
