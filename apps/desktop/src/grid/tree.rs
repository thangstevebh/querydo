//! A document edited in the tree of the value panel, where the values go that no cell shows. The
//! editor is the grid's, like that of a cell, so that a save, a run and a close treat what is
//! typed in it the same way. The panel draws it, in the row of the value.

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::table::TableState;
use gpui_kit::*;
use qd_core::{DocumentStep, DocumentValue, NodeClass};
use rust_i18n::t;

use super::documents::{self, Typed};
use super::{Editing, Field, ResultGrid, field_input};
use crate::edit::Refusal;
use crate::theme::{color, tokens};

/// Room for a name of a dozen characters, beside its value.
const NAME_WIDTH: Pixels = px(92.);
const NAME_LEAST: Pixels = px(52.);
/// Room for the value, whatever its key and its kind take.
const VALUE_LEAST: Pixels = px(72.);
const FIELD_HEIGHT: Pixels = px(20.);
const FIELD_X: Pixels = px(5.);

/// Where what is typed goes.
pub(super) enum Spot {
    /// In a cell: the column of the result.
    Cell(usize),
    Tree(InTree),
}

pub(super) struct InTree {
    /// The value, or the object the new key goes into.
    at: Vec<DocumentStep>,
    new: Option<NewKey>,
    /// The panel has to bring its row into view.
    unseen: bool,
}

struct NewKey {
    name: Entity<InputState>,
    /// The key its row comes after until it is kept; the last one for `None`.
    after: Option<Vec<DocumentStep>>,
    /// The user chose the kind, so the name does not.
    kind_chosen: bool,
    /// What is wrong is the name.
    wrong: bool,
    _events: Subscription,
}

impl Spot {
    pub fn is_new(&self) -> bool {
        self.new_key().is_some()
    }

    pub fn kind_chosen(&mut self) {
        if let Spot::Tree(InTree { new: Some(new), .. }) = self {
            new.kind_chosen = true;
        }
    }

    fn new_key(&self) -> Option<&NewKey> {
        match self {
            Spot::Tree(spot) => spot.new.as_ref(),
            Spot::Cell(_) => None,
        }
    }
}

/// Why what is typed can't be kept.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Wrong {
    why: SharedString,
    /// It is the name of a new key.
    name: bool,
}

impl From<SharedString> for Wrong {
    fn from(why: SharedString) -> Self {
        Self { why, name: false }
    }
}

impl Wrong {
    fn name(why: impl Into<SharedString>) -> Self {
        Self {
            why: why.into(),
            name: true,
        }
    }
}

impl Editing {
    /// Says it beside the text, in the place of its kinds.
    pub(super) fn say(&mut self, wrong: Option<Wrong>) {
        if let Spot::Tree(InTree { new: Some(new), .. }) = &mut self.spot {
            new.wrong = wrong.as_ref().is_some_and(|wrong| wrong.name);
        }
        if let Some(typed) = &mut self.typed {
            if wrong.is_some() {
                typed.menu = None;
            }
            typed.problem = wrong.map(|wrong| wrong.why);
        }
    }

    /// A new key with neither a name nor a value: there is nothing to keep.
    pub(super) fn is_blank(&self, cx: &App) -> bool {
        let new = self.spot.new_key();
        new.is_some_and(|new| new.name.read(cx).value().is_empty()) && self.text(cx).is_empty()
    }

    fn in_tree(&self) -> Option<&InTree> {
        match &self.spot {
            Spot::Tree(spot) => Some(spot),
            Spot::Cell(_) => None,
        }
    }
}

/// Where in the tree the editor goes.
#[derive(Clone, Debug, PartialEq)]
pub enum TreeSpot {
    /// In the row of this value.
    Value(Vec<DocumentStep>),
    /// In a row of its own in `object`, after the key `after` or as the last one.
    NewKey {
        object: Vec<DocumentStep>,
        after: Option<Vec<DocumentStep>>,
    },
}

/// The parts of the editor, for the row the panel draws.
pub struct TreeFields {
    pub name: Option<AnyElement>,
    /// `None` while the value is typed in the large editor, which is `under` the row.
    pub value: Option<AnyElement>,
    pub kind: Option<AnyElement>,
    /// Why the text can't be kept, or the large editor.
    pub under: Option<AnyElement>,
}

impl ResultGrid {
    /// The row, as loaded, whose document is being edited in the tree, and where in it.
    pub fn tree_spot(&self) -> Option<(usize, TreeSpot)> {
        let editing = self.editing.as_ref()?;
        let InTree { at, new, .. } = editing.in_tree()?;
        let spot = match new {
            None => TreeSpot::Value(at.clone()),
            Some(new) => TreeSpot::NewKey {
                object: at.clone(),
                after: new.after.clone(),
            },
        };
        Some((editing.row, spot))
    }

    /// The row, as shown, whose document is being edited in the tree: the panel stays with it.
    pub fn tree_row(&self) -> Option<usize> {
        let editing = self.editing.as_ref().filter(|it| it.in_tree().is_some())?;
        self.shown_row(editing.row)
    }

    /// Whether the editor has to come into view, once.
    pub fn take_unseen(&mut self) -> bool {
        let editing = self.editing.as_mut();
        match editing.map(|editing| &mut editing.spot) {
            Some(Spot::Tree(spot)) => std::mem::take(&mut spot.unseen),
            _ => false,
        }
    }

    /// The key typed last, once.
    pub fn take_new_key(&mut self) -> Option<Vec<DocumentStep>> {
        self.new_key.take()
    }

    /// The editor takes the keys again. The field of the name when that is what is wrong.
    pub(super) fn held_in_tree(&mut self) -> Option<Entity<InputState>> {
        let spot = self.editing.as_mut().map(|editing| &mut editing.spot);
        let Some(Spot::Tree(spot)) = spot else {
            return None;
        };
        spot.unseen = true;
        let new = spot.new.as_ref().filter(|new| new.wrong)?;
        Some(new.name.clone())
    }

    /// The editor in the tree takes the keys, when none of its fields has them.
    pub fn focus_in_tree(
        table: &mut TableState<Self>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate();
        let editing = grid.editing.as_ref();
        let Some(editing) = editing.filter(|it| it.in_tree().is_some()) else {
            return;
        };
        let value = editing.field.focus_handle(cx);
        let name = editing.spot.new_key().map(|new| new.name.focus_handle(cx));
        let has = |field: &FocusHandle| field.contains_focused(window, cx);
        if !has(&value) && !name.as_ref().is_some_and(has) {
            window.focus(&name.unwrap_or(value), cx);
        }
    }

    /// The keys went from the one field of a new key to the other.
    pub(super) fn in_new_key(&self, window: &Window, cx: &App) -> bool {
        let Some(editing) = &self.editing else {
            return false;
        };
        let value = editing.field.focus_handle(cx);
        editing.spot.new_key().is_some_and(|new| {
            new.name.focus_handle(cx).is_focused(window) || value.is_focused(window)
        })
    }

    /// Where the value goes: for a new key, into its object under the name typed.
    pub(super) fn place_in(
        &self,
        row: usize,
        spot: &InTree,
        cx: &App,
    ) -> Result<Vec<DocumentStep>, Wrong> {
        let Some(new) = &spot.new else {
            return Ok(spot.at.clone());
        };
        let name = new.name.read(cx).value().to_string();
        if name.is_empty() {
            return Err(Wrong::name(t!("documents.key_unnamed")));
        }
        let mut at = spot.at.clone();
        at.push(DocumentStep::Key(name.clone()));
        if let Err(refusal) = self.may_edit_at(row, &at) {
            return Err(match refusal {
                Refusal::Cell(why) => Wrong::name(why),
                Refusal::Checking | Refusal::Result => Wrong::default(),
            });
        }
        let document = self.document_of(row);
        if document.is_some_and(|(buffer, row)| buffer.edited_text(row, &at).is_some()) {
            return Err(Wrong::name(t!("documents.key_there", key = name)));
        }
        Ok(at)
    }

    /// An editor in the tree for the value at `at`, which is of this class; an object, an array
    /// and a text of many lines go into the large one.
    pub fn edit_in_tree(
        table: &mut TableState<Self>,
        row: usize,
        at: Vec<DocumentStep>,
        class: NodeClass,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<(), Refusal> {
        Self::keep_edit(table, false, window, cx)?;
        let grid = table.delegate_mut();
        let left_out = grid.is_made_id(row, &at);
        let null = left_out || class == NodeClass::Null;
        let started = grid.may_edit_at(row, &at).and_then(|()| {
            let typed = grid.typed_at(row, &at, null);
            typed.ok_or(Refusal::Checking)
        });
        let (text, typed) = match started {
            Ok(started) => started,
            Err(refusal) => {
                grid.refused(&refusal);
                cx.notify();
                return Err(refusal);
            }
        };
        let spot = Spot::Tree(InTree {
            at,
            new: None,
            unseen: true,
        });
        let branch = matches!(class, NodeClass::Object | NodeClass::Array);
        if branch || documents::is_large(&qd_core::Value::Null, &text) {
            let end = text.len();
            Self::open_area(
                table,
                (row, spot),
                text,
                end,
                Some(typed),
                false,
                window,
                cx,
            );
        } else {
            let placeholder: SharedString = match null {
                true if left_out => t!("edit.unset_auto").into(),
                true => "NULL".into(),
                false => SharedString::default(),
            };
            Self::open_line(
                table,
                (row, spot),
                text,
                placeholder,
                Some(typed),
                window,
                cx,
            );
        }
        Ok(())
    }

    /// Add Key: a row for its name and its value in `object`, after the key `after` or at the end.
    pub fn add_key(
        table: &mut TableState<Self>,
        row: usize,
        object: Vec<DocumentStep>,
        after: Option<Vec<DocumentStep>>,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<(), Refusal> {
        Self::keep_edit(table, false, window, cx)?;
        let grid = table.delegate_mut();
        let kind = grid
            .takes_key(row, &object)
            .and_then(|()| grid.usual_kind(&[]).ok_or(Refusal::Checking));
        let kind = match kind {
            Ok(kind) => kind,
            Err(refusal) => {
                grid.refused(&refusal);
                cx.notify();
                return Err(refusal);
            }
        };
        let name =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("documents.new_key_name")));
        let events = cx.subscribe_in(
            &name,
            window,
            |table: &mut TableState<Self>, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Blur) {
                    table.delegate_mut().name_typed(cx);
                }
                Self::field_event(table, event, window, cx)
            },
        );
        let spot = Spot::Tree(InTree {
            at: object,
            new: Some(NewKey {
                name: name.clone(),
                after,
                kind_chosen: false,
                wrong: false,
                _events: events,
            }),
            unseen: true,
        });
        let typed = Typed {
            kind,
            problem: None,
            menu: None,
            room: None,
        };
        Self::open_line(
            table,
            (row, spot),
            String::new(),
            t!("documents.new_key_value").into(),
            Some(typed),
            window,
            cx,
        );
        name.update(cx, |name, cx| name.focus(window, cx));
        Ok(())
    }

    /// Whether a key can come into `object`, whatever its name is.
    pub fn takes_key(&self, row: usize, object: &[DocumentStep]) -> Result<(), Refusal> {
        let mut at = object.to_vec();
        at.push(DocumentStep::Key("key".into()));
        self.may_edit_at(row, &at)
    }

    /// A value of the kind the key has in the other documents is what comes next.
    fn name_typed(&mut self, cx: &App) {
        let Some(editing) = &self.editing else {
            return;
        };
        let Some(InTree {
            at, new: Some(new), ..
        }) = editing.in_tree()
        else {
            return;
        };
        let name = new.name.read(cx).value().to_string();
        if new.kind_chosen || name.is_empty() || !editing.text(cx).is_empty() {
            return;
        }
        let mut at = at.clone();
        at.push(DocumentStep::Key(name));
        let kind = self.usual_kind(&at);
        let typed = self.editing.as_mut().and_then(|it| it.typed.as_mut());
        if let Some((typed, kind)) = typed.zip(kind) {
            typed.kind = kind;
        }
    }

    /// From the name of a new key to its value, or `back`. False when there is no such way.
    pub fn next_field(
        table: &mut TableState<Self>,
        back: bool,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> bool {
        let Some(editing) = &table.delegate().editing else {
            return false;
        };
        let (Some(new), Field::Line(value)) = (editing.spot.new_key(), &editing.field) else {
            return false;
        };
        let (name, value) = (new.name.clone(), value.clone());
        let on_name = name.focus_handle(cx).is_focused(window);
        if on_name == back {
            return false;
        }
        let next = if back { name } else { value };
        next.update(cx, |next, cx| next.focus(window, cx));
        true
    }

    /// `None` takes the key out of the document; `null` is not that.
    fn put_in_tree(
        table: &mut TableState<Self>,
        row: usize,
        at: Vec<DocumentStep>,
        to: Option<DocumentValue>,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<(), Refusal> {
        let grid = table.delegate_mut();
        if let Err(refusal) = grid.may_edit_at(row, &at) {
            grid.refused(&refusal);
            cx.notify();
            return Err(refusal);
        }
        grid.drop_in_tree(row, &at);
        grid.put_place(row, at, to, cx)
    }

    pub fn null_in_tree(
        table: &mut TableState<Self>,
        row: usize,
        at: Vec<DocumentStep>,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<(), Refusal> {
        let target = table.delegate().edit.target_document();
        let Some(null) = target.map(|target| target.texts.null_value()) else {
            return Err(Refusal::Result);
        };
        Self::put_in_tree(table, row, at, Some(null), cx)
    }

    pub fn remove_in_tree(
        table: &mut TableState<Self>,
        row: usize,
        at: Vec<DocumentStep>,
        cx: &mut Context<TableState<Self>>,
    ) -> Result<(), Refusal> {
        Self::put_in_tree(table, row, at, None, cx)
    }

    /// Revert: the value at `at`, and those inside it, as they were read.
    pub fn revert_in_tree(
        table: &mut TableState<Self>,
        row: usize,
        at: Vec<DocumentStep>,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        grid.drop_in_tree(row, &at);
        grid.revert_place(row, at);
        cx.notify();
    }

    /// What is typed at `at` or inside it goes: it is about to be something else.
    fn drop_in_tree(&mut self, row: usize, at: &[DocumentStep]) {
        let there = |editing: &Editing| {
            let spot = editing.in_tree();
            editing.row == row && spot.is_some_and(|spot| spot.at.starts_with(at))
        };
        if self.editing.as_ref().is_some_and(there) {
            self.editing = None;
        }
    }

    /// What the row of the editor is made of.
    pub fn tree_fields(&self, cx: &mut Context<TableState<Self>>) -> Option<TreeFields> {
        let editing = self.editing.as_ref()?;
        let spot = editing.in_tree()?;
        let typed = editing.typed.as_ref()?;
        let wrong = typed.problem.is_some();
        let named = spot.new.as_ref();
        let wrong_name = named.is_some_and(|new| new.wrong);
        let name = named.map(|new| {
            let field = framed("tree-name", &new.name, wrong_name, cx);
            let field = field.flex_initial().w(NAME_WIDTH).min_w(NAME_LEAST);
            field.into_any_element()
        });
        let (value, kind, under) = match &editing.field {
            Field::Line(input) => {
                let field = framed("tree-value", input, wrong && !wrong_name, cx);
                let text = match named.filter(|new| new.wrong) {
                    Some(new) => new.name.read(cx).value(),
                    None => input.read(cx).value(),
                };
                (
                    Some(field.flex_1().min_w(VALUE_LEAST).into_any_element()),
                    Some(self.kind_button(typed, cx)),
                    Self::problem_box(typed, &text, cx),
                )
            }
            Field::Area(area) => (None, None, Some(self.render_area(area, Some(typed), cx))),
        };
        Some(TreeFields {
            name,
            value,
            kind,
            under,
        })
    }
}

/// A field with the frame of an editor drawn over it.
fn framed(
    id: &'static str,
    input: &Entity<InputState>,
    wrong: bool,
    cx: &App,
) -> impl Styled + IntoElement + use<> {
    let tokens = tokens(cx);
    div()
        .id(id)
        .test_support()
        .relative()
        .h(FIELD_HEIGHT)
        .bg(color(tokens.bg))
        .child(field_input(input, FIELD_X, cx))
        .child(
            div()
                .absolute()
                .inset_0()
                .border_2()
                .border_color(color(if wrong { tokens.err } else { tokens.accent })),
        )
}
