//! Edits in the tree of a document. The grid keeps what is typed and what comes of it
//! (`crate::grid::tree`): a value edited here shows in its cell there, and the other way round.

use gpui_kit::component::input::{Enter, Escape, IndentInline, OutdentInline};
use qd_core::NoDocumentEdit;

use super::*;
use crate::ChooseKind;
use crate::grid::documents::KIND_CONTEXT;
use crate::grid::tree::TreeSpot;

type Grid = TableState<ResultGrid>;

const MARK_WIDTH: Pixels = px(3.);
/// The editor of a value deep in a narrow panel stands less far in, so that it keeps this much.
const EDITOR_WIDTH: Pixels = px(216.);

/// The row of the tree that is being edited.
pub(super) struct EditorPlace {
    pub ix: usize,
    /// It is the row of a new key, between those of the document.
    pub own_row: bool,
    depth: usize,
}

/// `4 changes`.
pub(super) fn changes_text(changes: usize) -> String {
    match changes {
        1 => t!("documents.changes_one").into(),
        changes => t!("documents.changes", changes = count(changes)).into(),
    }
}

/// The bar at the left of a row that an edit changed.
pub(super) fn mark_bar(mark: Mark, cx: &App) -> Option<Div> {
    let tokens = tokens(cx);
    let ink = match mark {
        Mark::Same => return None,
        Mark::Changed => tokens.warn,
        Mark::Added => tokens.ok,
        Mark::Removed => tokens.err,
    };
    let bar = div().absolute().left_0().top_0().bottom_0();
    Some(bar.w(MARK_WIDTH).bg(color(ink)))
}

pub(super) fn indent(depth: usize) -> Pixels {
    px(6. + depth.min(TREE_STEPS) as f32 * TREE_STEP)
}

impl ValuePanel {
    fn on_grid<R>(
        &self,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Grid, usize, &mut Context<Grid>) -> R,
    ) -> Option<R> {
        let pick = self.document_pick()?;
        let loaded = pick.loaded;
        let done = pick.table.update(cx, |table, cx| act(table, loaded, cx));
        done.ok()
    }

    /// The documents take edits now: no save is on its way.
    fn takes_edits(&self, cx: &App) -> bool {
        let source = self.document_pick().and_then(|pick| pick.source.upgrade());
        source.is_some_and(|source| source.read(cx).takes_edits())
    }

    /// What is typed in the tree goes into the document before something else is done there. False
    /// when it can't: its editor has the keys then.
    pub fn leave_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let left = self.on_grid(cx, |table, _, cx| {
            table.delegate().tree_row().is_none()
                || ResultGrid::keep_edit(table, true, window, cx).is_ok()
        });
        left.unwrap_or(true)
    }

    /// The keys of the tree are those of the grid it belongs to.
    pub(super) fn focus_grid(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.on_grid(cx, |table, _, cx| {
            window.focus(&table.focus_handle(cx), cx);
        });
    }

    /// `Enter` in the grid with a row of the tree marked; false when there is none.
    pub fn edit_marked(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(Picked::Document(pick)) = self.latest() else {
            return false;
        };
        let (shown, table) = (pick.row, pick.table.upgrade());
        let picked = table.and_then(|table| ResultGrid::picked_row(table.read(cx)));
        let Some(at) = self.marked.as_ref().filter(|_| picked == Some(shown)) else {
            return false;
        };
        let row = self.tree().iter().find(|row| row.is_at(at)).cloned();
        if let Some(row) = &row {
            self.edit_row(row, window, cx);
        }
        row.is_some()
    }

    pub(super) fn edit_row(&mut self, row: &TreeRow, window: &mut Window, cx: &mut Context<Self>) {
        let class = row.class().filter(|_| row.mark != Mark::Removed);
        let Some(class) = class.filter(|_| self.takes_edits(cx)) else {
            return;
        };
        let at = row.steps();
        self.marked = Some(at.clone());
        self.on_grid(cx, |table, loaded, cx| {
            let _ = ResultGrid::edit_in_tree(table, loaded, at, class, window, cx);
        });
        cx.notify();
    }

    /// Add Key After, or Add Key into an item, which opens.
    fn add_key(&mut self, row: &TreeRow, window: &mut Window, cx: &mut Context<Self>) {
        if !self.takes_edits(cx) {
            return;
        }
        let at = row.steps();
        let (object, after) = match row.is_item() {
            true => (at, None),
            false => (at[..at.len() - 1].to_vec(), Some(at)),
        };
        if row.is_item() && row.is_branch() && !row.is_open() {
            self.opened.insert(row.path.clone(), PART);
            self.prepare_again(window, cx);
        }
        self.on_grid(cx, |table, loaded, cx| {
            let _ = ResultGrid::add_key(table, loaded, object, after, window, cx);
        });
        cx.notify();
    }

    fn act_on(
        &mut self,
        at: Vec<DocumentStep>,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Grid, usize, Vec<DocumentStep>, &mut Context<Grid>),
    ) {
        if self.takes_edits(cx) {
            self.on_grid(cx, |table, loaded, cx| act(table, loaded, at, cx));
            cx.notify();
        }
    }

    /// What an edit can make of the value of `row`.
    pub(super) fn edit_items(&self, row: &TreeRow, cx: &mut Context<Self>) -> [MenuItem; 5] {
        let at = row.steps();
        let item = row.is_item();
        let takes = self.takes_edits(cx);
        let can = self.on_grid(cx, |table, loaded, _| {
            let grid = table.delegate();
            let object = if item { &at[..] } else { &at[..at.len() - 1] };
            let is_object = !item || row.class() == Some(NodeClass::Object);
            (
                grid.may_edit_at(loaded, &at).is_ok(),
                is_object && grid.takes_key(loaded, object).is_ok(),
            )
        });
        let (editable, takes_key) = can.filter(|_| takes).unwrap_or_default();
        let editable = editable && row.mark != Mark::Removed;
        let edited = self.document_pick().and_then(|pick| pick.edited.as_ref());
        let mut changes = edited.iter().flat_map(|edited| edited.changes.iter());
        let edited = changes.any(|change| {
            change.at.starts_with(&at) || (row.mark != Mark::Same && at.starts_with(&change.at))
        });

        let (value, after) = (row.clone(), row.clone());
        let (null, removed, reverted) = (at.clone(), at.clone(), at);
        let edit = MenuItem::new("menu-edit-value", t!("documents.edit_value"))
            .icon(IconName::Pencil)
            .keys(crate::shortcuts::label("enter"))
            .disabled(!editable)
            .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                this.edit_row(&value, window, cx)
            }));
        let set_null = MenuItem::new("menu-set-null", t!("edit.set_null"))
            .disabled(!editable)
            .on_choose(ui::listen(cx, move |this: &mut Self, _, cx| {
                this.act_on(null.clone(), cx, |table, row, at, cx| {
                    let _ = ResultGrid::null_in_tree(table, row, at, cx);
                })
            }));
        let remove = MenuItem::new("menu-remove-key", t!("documents.remove_key"))
            .disabled(item || !editable)
            .on_choose(ui::listen(cx, move |this: &mut Self, _, cx| {
                this.act_on(removed.clone(), cx, |table, row, at, cx| {
                    let _ = ResultGrid::remove_in_tree(table, row, at, cx);
                })
            }));
        let remove = match item {
            true => remove.detail(NoDocumentEdit::Item.to_string()),
            false => remove,
        };
        let label = match item {
            true => t!("documents.add_key"),
            false => t!("documents.add_key_after"),
        };
        let add = MenuItem::new("menu-add-key", label)
            .disabled(!takes_key)
            .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                this.add_key(&after, window, cx)
            }));
        let revert = MenuItem::new("menu-revert", t!("documents.revert"))
            .icon(IconName::Undo2)
            .disabled(!takes || !edited)
            .on_choose(ui::listen(cx, move |this: &mut Self, _, cx| {
                this.act_on(reverted.clone(), cx, ResultGrid::revert_in_tree)
            }));
        [edit, set_null, remove, add, revert]
    }

    /// Which row the editor of the document shown is in, or goes between.
    pub(super) fn editor_place(&self, cx: &App) -> Option<EditorPlace> {
        let pick = self.document_pick()?;
        let shown = self.shown.as_ref().filter(|it| it.view == View::Tree)?;
        let table = pick.table.upgrade()?;
        let (row, spot) = table.read(cx).delegate().tree_spot()?;
        if row != pick.loaded {
            return None;
        }
        let rows = &shown.rows;
        match spot {
            TreeSpot::Value(at) => {
                let here = |row: &TreeRow| row.is_at(&at) && row.mark != Mark::Removed;
                Some(EditorPlace {
                    ix: rows.iter().position(here)?,
                    own_row: false,
                    depth: at.len().saturating_sub(1),
                })
            }
            TreeSpot::NewKey { object, after } => {
                let around = after.as_ref().unwrap_or(&object);
                let last = rows
                    .iter()
                    .rposition(|row| row.is_at(around) || row.is_inside(around))?;
                Some(EditorPlace {
                    ix: last + 1,
                    own_row: true,
                    depth: object.len(),
                })
            }
        }
    }

    /// What is being edited is in sight, though the panel showed the document of another tab
    /// meanwhile: the tree, with the branches around it open.
    pub(super) fn open_to_editor(&mut self, pick: &DocumentPick, cx: &App) {
        let spot = pick.table.upgrade();
        let spot = spot.and_then(|table| table.read(cx).delegate().tree_spot());
        let at = match spot {
            Some((row, TreeSpot::Value(at))) if row == pick.loaded => at,
            Some((row, TreeSpot::NewKey { mut object, .. })) if row == pick.loaded => {
                object.push(DocumentStep::Key(String::new()));
                object
            }
            _ => return,
        };
        self.picked.insert(Kind::Document, View::Tree);
        let mut path = Vec::new();
        for two in at.windows(2) {
            path.push(match &two[0] {
                DocumentStep::Key(key) => key.clone(),
                DocumentStep::Item(place) => place.to_string(),
            });
            let least = match two[1] {
                DocumentStep::Item(place) => (place + 1).next_multiple_of(PART),
                DocumentStep::Key(_) => PART,
            };
            let shown = self.opened.entry(path.clone()).or_insert(least);
            *shown = least.max(*shown);
        }
    }

    pub(super) fn show_marked(&self) {
        let marked = self.marked.as_ref();
        let ix = marked.and_then(|at| self.tree().iter().position(|row| row.is_at(at)));
        if let Some(ix) = ix {
            self.tree_scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    /// The editor comes into view when it opens, and when it can't be left. One that opened before
    /// the tree was there lost the keys, and gets them now.
    pub(super) fn show_editor(
        &self,
        editor: &EditorPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let unseen = self.on_grid(cx, |table, _, _| table.delegate_mut().take_unseen());
        if unseen == Some(true) {
            self.tree_scroll
                .scroll_to_item(editor.ix, ScrollStrategy::Nearest);
            cx.defer_in(window, |this, window, cx| {
                this.on_grid(cx, |table, _, cx| {
                    ResultGrid::focus_in_tree(table, window, cx)
                });
            });
        }
    }

    /// `row`: that of the value being edited; none for a new key.
    pub(super) fn editor_row(
        &self,
        editor: &EditorPlace,
        row: Option<&TreeRow>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fields = self.on_grid(cx, |table, _, cx| table.delegate().tree_fields(cx));
        let Some(fields) = fields.flatten() else {
            return div().h(px(TREE_ROW)).into_any_element();
        };
        let tokens = tokens(cx);
        let mark = row.map_or(Mark::Added, |row| row.mark);
        let label: SharedString = match row {
            Some(row) => row.name().to_owned().into(),
            None => t!("documents.add_key").into(),
        };
        let name = fields.name.unwrap_or_else(|| {
            div()
                .min_w_0()
                .max_w(relative(0.4))
                .truncate()
                .text_color(color(tokens.kw))
                .child(label.clone())
                .into_any_element()
        });
        let value = fields.value.unwrap_or_else(|| {
            let text = match row.map(|row| &row.line) {
                Some(Line::Value { text, .. }) => text.clone(),
                _ => String::new(),
            };
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(color(tokens.fg2))
                .child(text)
                .into_any_element()
        });
        let keys = h_flex()
            .h_full()
            .flex_1()
            .min_w(EDITOR_WIDTH)
            .gap(px(6.))
            .key_context(KIND_CONTEXT)
            .on_action(cx.listener(|this, _: &ChooseKind, window, cx| {
                this.on_grid(cx, |table, _, cx| ResultGrid::open_kinds(table, window, cx));
            }))
            .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                cx.stop_propagation();
                this.enter(action.shift, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                cx.stop_propagation();
                this.on_grid(cx, |table, _, cx| {
                    ResultGrid::finish_edit(table, false, true, window, cx)
                });
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                cx.stop_propagation();
                this.next_value(false, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                cx.stop_propagation();
                this.next_value(true, window, cx);
            }))
            .child(name)
            .child(value)
            .children(fields.kind.map(|kind| div().flex_none().child(kind)));
        h_flex()
            .id("document-editor")
            .test_support()
            .aria_label(label)
            .relative()
            .w_full()
            .h(px(TREE_ROW))
            .pr(px(6.))
            .whitespace_nowrap()
            .bg(color(match row {
                Some(_) => tokens.sel_strong,
                None => tokens.edit,
            }))
            .children(mark_bar(mark, cx))
            .child(
                div()
                    .flex_initial()
                    .min_w(px(6.))
                    .w(indent(editor.depth) + px(ICON_SM + 6.)),
            )
            .child(keys)
            .children(fields.under)
            .into_any_element()
    }

    /// `Enter`: from the name of a new key to its value, then into the document. With `Shift` the
    /// value goes on in the large editor, with a line break.
    fn enter(&mut self, shift: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.on_grid(cx, |table, _, cx| {
            if ResultGrid::next_field(table, false, window, cx) {
                return;
            }
            if shift {
                ResultGrid::to_area(table, window, cx);
            } else {
                ResultGrid::finish_edit(table, true, true, window, cx);
            }
        });
    }

    /// `Tab`: the next value of the tree that can be typed in its row; `back`, the one before.
    fn next_value(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let moved = self.on_grid(cx, |table, _, cx| {
            ResultGrid::next_field(table, back, window, cx)
        });
        let editor = self.editor_place(cx).filter(|_| moved == Some(false));
        let Some(editor) = editor else {
            return;
        };
        let after = editor.ix + usize::from(!editor.own_row);
        let next = self.on_grid(cx, |table, loaded, cx| {
            if !ResultGrid::finish_edit(table, true, true, window, cx) {
                return None;
            }
            let grid = table.delegate();
            let typeable = |row: &&TreeRow| {
                matches!(row.line, Line::Value { inside: None, .. })
                    && row.mark != Mark::Removed
                    && grid.may_edit_at(loaded, &row.steps()).is_ok()
            };
            let rows = self.tree();
            match back {
                true => rows[..editor.ix].iter().rev().find(typeable).cloned(),
                false => rows[after..].iter().find(typeable).cloned(),
            }
        });
        if let Some(row) = next.flatten() {
            self.edit_row(&row, window, cx);
        }
    }
}
