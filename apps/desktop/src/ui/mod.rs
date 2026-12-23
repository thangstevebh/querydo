//! The component set: one place for each control, at two sizes, and for what tells what is going
//! on: waiting, tooltips, messages, toasts, empty areas, labels, the splitter. A screen picks the
//! kind and the size; height, padding, colors, hover and keys come from here.

pub mod button;
pub mod date_picker;
pub mod empty;
pub mod field;
pub mod input;
pub mod label;
pub mod list;
pub mod menu;
pub mod message;
pub mod picker;
pub mod progress;
pub mod segmented;
pub mod spinner;
pub mod splitter;
pub mod tabs;
pub mod toast;
pub mod toggle;
pub mod tooltip;
pub mod wrap;

pub use message::Tone;

use std::sync::Arc;

use gpui_kit::*;

use crate::theme::{HIT, HIT_LG, ICON, ICON_SM, TEXT, TEXT_SM};

// `ui` is gpui-component's namespace; two actions of one name would bind as one.
actions!(
    controls,
    [
        Up,
        Down,
        First,
        Last,
        Choose,
        Close,
        OpenSub,
        CloseSub,
        OpenMenu,
        PreviousChoice,
        NextChoice,
        PreviousDay,
        NextDay,
        PreviousWeek,
        NextWeek
    ]
);

/// Lists and menus: ↑ ↓ Home End.
pub const LIST: &str = "QdList";
/// An open menu: `Enter` chooses, `Esc` closes it and nothing else.
pub const MENU: &str = "QdMenu";
/// A picker with the focus: ↓ and `Enter` open its menu, as `Space` does.
pub const PICKER: &str = "QdPicker";
/// A segmented control with the focus: ← → move the choice.
pub const SEGMENTS: &str = "QdSegments";
/// The days of a calendar with the focus: ← → move a day, ↑ ↓ a week.
pub const CALENDAR: &str = "QdCalendar";

/// The two sizes: regular (28) in dialogs and on the toolbar, small (24) in the thick bars, the
/// tree's filter and fields inside a table's row.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Size {
    #[default]
    Regular,
    Small,
}

impl Size {
    pub fn height(self) -> f32 {
        match self {
            Size::Regular => HIT_LG,
            Size::Small => HIT,
        }
    }

    pub fn text(self) -> f32 {
        match self {
            Size::Regular => TEXT,
            Size::Small => TEXT_SM,
        }
    }

    /// The icon of a labeled button; inside a field it is always the small one.
    pub fn icon(self) -> f32 {
        match self {
            Size::Regular => ICON,
            Size::Small => ICON_SM,
        }
    }

    /// The side padding of a field or picker.
    pub fn padding(self) -> f32 {
        match self {
            Size::Regular => 8.,
            Size::Small => 7.,
        }
    }
}

/// A second id under `id`, for state a component keeps beside the element of that id.
pub fn child_id(id: &ElementId, name: &'static str) -> ElementId {
    ElementId::NamedChild(Arc::new(id.clone()), name.into())
}

/// A focus handle that lives as long as the element of `id` is drawn, for a component that has
/// no view of its own.
pub fn keyed_focus(id: &ElementId, window: &mut Window, cx: &mut App) -> FocusHandle {
    window
        .use_keyed_state(child_id(id, "focus"), cx, |_, cx| cx.focus_handle())
        .read(cx)
        .clone()
}

/// The ring of keyboard focus is drawn only after a key moved the focus, as `focus_visible`.
pub fn ring_shown(focus: &FocusHandle, window: &Window) -> bool {
    focus.is_focused(window) && window.last_input_was_keyboard()
}

/// A handler for a component, run on the view that draws it.
pub fn listen<V, F>(cx: &Context<V>, f: F) -> impl Fn(&mut Window, &mut App) + 'static + use<V, F>
where
    V: 'static,
    F: Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
{
    let view = cx.entity().downgrade();
    move |window, cx| {
        let _ = view.update(cx, |view, cx| f(view, window, cx));
    }
}

/// [`listen`] for a handler that is given a value: the choice of a segmented control, the row
/// of a list.
pub fn listen_with<V, T, F>(
    cx: &Context<V>,
    f: F,
) -> impl Fn(T, &mut Window, &mut App) + 'static + use<V, T, F>
where
    V: 'static,
    T: 'static,
    F: Fn(&mut V, T, &mut Window, &mut Context<V>) + 'static,
{
    let view = cx.entity().downgrade();
    move |value, window, cx| {
        let _ = view.update(cx, |view, cx| f(view, value, window, cx));
    }
}
