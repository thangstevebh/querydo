//! A drag of connections, or of one folder, in the tree: when a press becomes a drag, the label
//! beside the pointer, the folder under it, how fast the tree scrolls near an edge. The sidebar
//! runs it. A table is dragged out of the tree, to the canvas of a Visual tab.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::*;
use qd_store::{ConnectionId, FolderId};

use crate::sidebar::Sidebar;
use crate::theme::{ICON_SM, TEXT_SM, color, tokens};
use crate::tree::NodeKey;

/// The pointer goes this far before a press is a drag, so a press whose hand shook is still one.
/// GPUI starts its own drag at 2 and offers no other distance: until this one nothing shows, and
/// a release is the press.
const STARTS_AFTER: f64 = 4.;

/// How long the pointer rests on a closed folder before it opens.
pub const OPENS_AFTER: Duration = Duration::from_millis(600);

/// The tree scrolls with the pointer this near its top or bottom edge, or past it.
const EDGE: f32 = 24.;
/// Pixels a tick, at the inner side of the edge and from twice its height on.
const SLOWEST: f32 = 1.;
const FASTEST: f32 = 24.;
pub const SCROLL_TICK: Duration = Duration::from_millis(16);

/// The label stands this far from the pointer, right and down.
const LABEL_GAP: f32 = 12.;
const LABEL_WIDTH: f32 = 240.;

/// What GPUI's drag carries; [`Drag`] has the rest.
pub struct RowDrag {
    /// For a canvas to take; a connection or a folder moves in the tree only.
    pub table: Option<DraggedTable>,
}

pub struct DraggedTable {
    pub connection: ConnectionId,
    pub namespace: Arc<str>,
    pub relation: Arc<str>,
}

/// The left button went down on a row that can move.
pub struct Press {
    pub key: NodeKey,
    pub at: Point<Pixels>,
    pub clicks: usize,
    pub modifiers: Modifiers,
}

impl Press {
    pub fn is_drag(&self, at: Point<Pixels>) -> bool {
        (at - self.at).magnitude() >= STARTS_AFTER
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Over {
    /// Not over the tree, or over the place the rows are in: a release moves nothing.
    Nothing,
    /// The folder that moves, or one inside it.
    Barred,
    /// A folder, or the top level.
    Place(Option<FolderId>),
}

pub struct Drag {
    /// Connections, one folder, or one table.
    pub keys: Vec<NodeKey>,
    pub label: SharedString,
    /// The folder that moves and those inside it.
    pub barred: HashSet<FolderId>,
    pub at: Point<Pixels>,
    pub over: Over,
    /// The closed folder the pointer rests on.
    pub opening: Option<(FolderId, Task<()>)>,
    pub scrolling: Option<Task<()>>,
    /// `Esc`, wherever the focus is.
    pub _escape: Subscription,
}

/// Pixels to scroll in one tick with the pointer at `y`; above 0 is down.
pub fn scroll_speed(y: Pixels, top: Pixels, bottom: Pixels) -> Pixels {
    let into = |depth: Pixels| {
        let depth = (f32::from(depth) / (2. * EDGE)).min(1.);
        (depth > 0.).then_some(SLOWEST + depth * (FASTEST - SLOWEST))
    };
    let up = into(top + px(EDGE) - y);
    let down = into(y - (bottom - px(EDGE)));
    match (up, down) {
        // A tree lower than both edges scrolls to the nearer one.
        (Some(up), Some(down)) if up == down => px(0.),
        (Some(up), down) if down.is_none_or(|down| up > down) => px(-up),
        (_, Some(down)) => px(down),
        _ => px(0.),
    }
}

/// What follows the pointer: "3 connections", or the one row's name.
pub struct DragLabel {
    sidebar: WeakEntity<Sidebar>,
    /// Where in the row GPUI took the drag: it draws this view from the row's corner.
    grabbed: Point<Pixels>,
}

impl DragLabel {
    pub fn new(sidebar: WeakEntity<Sidebar>, grabbed: Point<Pixels>) -> Self {
        Self { sidebar, grabbed }
    }
}

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sidebar = self.sidebar.upgrade();
        let Some(drag) = sidebar.as_ref().and_then(|sidebar| sidebar.read(cx).drag()) else {
            return Empty.into_any_element();
        };
        let tokens = tokens(cx);
        let icon = match drag.keys.first() {
            Some(NodeKey::Folder(_)) => IconName::Folder,
            Some(NodeKey::Relation(..)) => IconName::Table2,
            _ => IconName::Database,
        };
        div()
            .pl(self.grabbed.x + px(LABEL_GAP))
            .pt(self.grabbed.y + px(LABEL_GAP))
            .child(
                h_flex()
                    .id("tree-drag")
                    .test_support()
                    .aria_label(drag.label.clone())
                    .max_w(px(LABEL_WIDTH))
                    .gap(px(6.))
                    .py(px(5.))
                    .px(px(8.))
                    .bg(color(tokens.bg))
                    .border_1()
                    .border_color(color(tokens.line))
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.fg))
                    .child(
                        Icon::new(icon)
                            .size(px(ICON_SM))
                            .flex_none()
                            .text_color(color(tokens.fg2)),
                    )
                    .child(div().min_w_0().truncate().child(drag.label.clone())),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Modifiers, point, px};

    use super::{FASTEST, NodeKey, Press, scroll_speed};

    #[test]
    fn a_press_is_a_drag_from_4_px() {
        let press = Press {
            key: NodeKey::NoConnection,
            at: point(px(100.), px(50.)),
            clicks: 1,
            modifiers: Modifiers::default(),
        };
        for (x, y, drag) in [
            (100., 50., false),
            (103.9, 50., false),
            (100., 46.1, false),
            (102., 53., false),
            (104., 50., true),
            (100., 46., true),
            (103., 53., true),
            (90., 80., true),
        ] {
            assert_eq!(press.is_drag(point(px(x), px(y))), drag, "{x}, {y}");
        }
    }

    #[test]
    fn the_tree_scrolls_near_its_edges_and_faster_past_them() {
        let speed = |y: f32| f32::from(scroll_speed(px(y), px(100.), px(500.)));
        assert_eq!(speed(300.), 0.);
        assert_eq!(speed(124.), 0.);
        assert_eq!(speed(476.), 0.);
        assert!(speed(123.) < 0. && speed(123.) > -3.);
        assert!(speed(477.) > 0. && speed(477.) < 3.);
        assert!(speed(100.) < speed(112.), "faster nearer the edge");
        assert_eq!(speed(76.), -FASTEST);
        assert_eq!(speed(0.), -FASTEST, "no faster from there on");
        assert_eq!(speed(524.), FASTEST);
        assert_eq!(speed(900.), FASTEST);
        for y in [101., 110., 123.] {
            assert_eq!(speed(y), -speed(600. - y), "the same at both ends");
        }
    }

    #[test]
    fn a_tree_lower_than_its_edges_scrolls_to_the_nearer() {
        let speed = |y: f32| f32::from(scroll_speed(px(y), px(0.), px(30.)));
        assert!(speed(5.) < 0.);
        assert_eq!(speed(15.), 0.);
        assert!(speed(25.) > 0.);
    }
}
