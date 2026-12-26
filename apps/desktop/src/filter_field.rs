//! The FILTER field of a collection: its text, the suggestions, the box it opens as over the grid,
//! and what is wrong with it. How the text is written is the tab's: JSON for points, the words of
//! the driver for documents.

use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::input::{EditorState, TextDecoration, TextDecorationCollection};
use gpui_kit::*;

use crate::collection_tab::CollectionView;
use crate::documents_tab::DocumentsView;
use crate::highlight;
use crate::suggest::Suggest;
use crate::theme::{color, tokens};

/// The white space of the text, which is all the field changes by itself.
pub trait Layout {
    /// For the open box, a condition a line; `None` leaves the text as it is.
    fn lines(&self, text: &str) -> Option<String>;

    /// For the closed field.
    fn line(&self, text: &str) -> Option<String>;

    /// The one object of the text, and where the caret of a box that opens goes in it.
    fn caret(&self, text: &str) -> Option<(Range<usize>, usize)>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct FilterProblem {
    pub text: SharedString,
    /// The bytes of the field's text to mark.
    pub at: Vec<Range<usize>>,
    /// A word the server named, marked wherever the text has it.
    pub word: Option<String>,
}

impl FilterProblem {
    pub fn new(text: impl Into<SharedString>, at: Vec<Range<usize>>) -> Self {
        Self {
            text: text.into(),
            at,
            word: None,
        }
    }

    fn places(&self, text: &str) -> Vec<Range<usize>> {
        let word = self.word.as_deref().filter(|word| !word.is_empty());
        let in_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
        let named = word.into_iter().flat_map(|word| {
            text.match_indices(word)
                .map(|(at, _)| at..at + word.len())
                .filter(|at| {
                    !text[..at.start].ends_with(in_name) && !text[at.end..].starts_with(in_name)
                })
        });
        self.at.iter().cloned().chain(named).collect()
    }
}

/// Marks in the text of `editor` what `problem` is about, and nothing without one.
pub fn underline(
    marks: &mut Option<TextDecorationCollection>,
    editor: &Entity<EditorState>,
    problem: Option<&FilterProblem>,
    cx: &mut App,
) {
    let style = HighlightStyle {
        underline: Some(UnderlineStyle {
            color: Some(color(tokens(cx).err)),
            thickness: px(1.),
            wavy: true,
        }),
        ..Default::default()
    };
    let text = editor.read(cx).value();
    let places = problem.map_or_else(Vec::new, |problem| problem.places(&text));
    let marked = places.into_iter();
    let marked = marked.map(|range| TextDecoration::new(range, style));
    decorate(marks, editor, marked.collect(), cx);
}

/// Puts `decorations` in the place of those `held` has.
pub fn decorate(
    held: &mut Option<TextDecorationCollection>,
    editor: &Entity<EditorState>,
    decorations: Vec<TextDecoration>,
    cx: &mut App,
) {
    match held {
        Some(held) => held.set(decorations, cx),
        None if !decorations.is_empty() => {
            *held = Some(editor.update(cx, |editor, cx| {
                editor.create_decorations_collection(decorations, cx)
            }));
        }
        None => {}
    }
}

pub struct FilterText {
    pub editor: Entity<EditorState>,
    pub suggest: Entity<Suggest>,
    /// Open as a box over the grid, laid out.
    pub expanded: bool,
    /// Text the app did not send, or what the server said of a filter.
    pub problem: Option<FilterProblem>,
    mark: Option<TextDecorationCollection>,
    layout: Rc<dyn Layout>,
}

impl FilterText {
    pub fn new(
        text: String,
        language: &'static str,
        layout: Rc<dyn Layout>,
        suggest: impl FnOnce(Entity<EditorState>, &mut App) -> Entity<Suggest>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .scroll_beyond_last_line(Some(0))
                .cursor_surrounding_lines(Some(0))
                .language(language);
            editor.set_soft_wrap(false, window, cx);
            editor.set_highlighter_factory(highlight::factory(), cx);
            if !text.is_empty() {
                editor.set_value(text, window, cx);
            }
            editor
        });
        Self {
            suggest: suggest(editor.clone(), cx),
            editor,
            expanded: false,
            problem: None,
            mark: None,
            layout,
        }
    }

    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    pub fn set_text(&self, text: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
        let text = text.into();
        self.editor
            .update(cx, |editor, cx| editor.set_value(text, window, cx));
    }

    pub fn set_problem(&mut self, problem: Option<FilterProblem>, cx: &mut App) {
        underline(&mut self.mark, &self.editor, problem.as_ref(), cx);
        self.problem = problem;
    }

    /// The field opens on the focus coming into it, the button at its end and `⌥↵`, and closes on
    /// the focus leaving it. `focus` puts the caret in the box it opens.
    pub fn set_expanded(&mut self, open: bool, focus: bool, window: &mut Window, cx: &mut App) {
        if self.expanded != open {
            self.expanded = open;
            self.lay_out(open, window, cx);
            self.editor.update(cx, |editor, cx| {
                editor.set_soft_wrap(open, window, cx);
                if !open {
                    editor.set_scroll_offset(point(px(0.), px(0.)), cx);
                }
            });
        }
        if focus && open {
            self.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    /// Esc, the button at the end of the box, `⌥↵` and a press outside: the box closes and the
    /// caret leaves the field, for the grid.
    pub fn leave(&mut self, grid: Option<FocusHandle>, window: &mut Window, cx: &mut App) {
        let focused = self.editor.focus_handle(cx).contains_focused(window, cx);
        self.set_expanded(false, false, window, cx);
        match grid.filter(|_| focused) {
            Some(grid) => window.focus(&grid, cx),
            None if focused => window.blur(cx),
            None => {}
        }
    }

    /// Text that cannot be laid out keeps its characters where they are, for its mark.
    fn lay_out(&mut self, open: bool, window: &mut Window, cx: &mut App) {
        let text = self.text(cx);
        let shown = match open {
            true => self.layout.lines(&text),
            false => self.layout.line(&text),
        };
        if let Some(shown) = shown.filter(|shown| *shown != text) {
            self.set_text(shown, window, cx);
            if let Some(problem) = self.problem.clone() {
                self.set_problem(Some(problem), cx);
            }
        }
        if open {
            self.caret_in_object(cx);
        }
    }

    /// The caret of a box that opens goes in the object, where a press puts it otherwise.
    fn caret_in_object(&mut self, cx: &mut App) {
        let editor = self.editor.read(cx);
        let cursor = editor.cursor();
        let Some((object, at)) = self.layout.caret(&editor.value()) else {
            return;
        };
        if object.start < cursor && cursor < object.end {
            return;
        }
        self.editor
            .update(cx, |editor, cx| editor.set_selected_range(at..at, cx));
    }
}

/// The tab in front, when it has the field.
#[derive(Clone)]
pub enum FilterTab {
    Points(Entity<CollectionView>),
    Documents(Entity<DocumentsView>),
}

impl FilterTab {
    pub fn field<'a>(&self, cx: &'a App) -> &'a FilterText {
        match self {
            Self::Points(view) => &view.read(cx).filter.field,
            Self::Documents(view) => view.read(cx).filter_text(),
        }
    }

    pub fn set_expanded(&self, open: bool, focus: bool, window: &mut Window, cx: &mut App) {
        match self {
            Self::Points(view) => {
                view.update(cx, |view, cx| view.set_expanded(open, focus, window, cx))
            }
            Self::Documents(view) => {
                view.update(cx, |view, cx| view.set_expanded(open, focus, window, cx))
            }
        }
    }

    pub fn leave(&self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Points(view) => view.update(cx, |view, cx| view.leave_field(window, cx)),
            Self::Documents(view) => view.update(cx, |view, cx| view.leave_field(window, cx)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FilterProblem;

    #[test]
    fn a_word_the_server_named_is_marked_where_the_text_has_it() {
        let mut problem = FilterProblem::new("unknown operator: $gt", Vec::new());
        problem.word = Some("$gt".into());
        let text = "{ total: { $gte: 1, $gt: 2 }, a: { $gt: 3 } }";
        let places = problem.places(text);
        assert_eq!(places.len(), 2);
        assert!(places.iter().all(|at| &text[at.clone()] == "$gt"));
        assert_eq!(places[0].start, text.find("$gt:").unwrap());
        assert!(problem.places("").is_empty());
        problem.word = Some(String::new());
        assert!(problem.places(text).is_empty());
    }
}
