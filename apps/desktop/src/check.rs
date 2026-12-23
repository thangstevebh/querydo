//! Checking the statement at the cursor before it runs: the server reads it on the metadata
//! connection, without running it, a second after the typing or the cursor stops. The marks of
//! errors after a run live here too, so both look and behave the same.

use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::component::RopeExt as _;
use gpui_kit::component::input::{
    EditorState, GutterDecoration, GutterDecorationCollection, TextDecoration,
    TextDecorationCollection,
};
use gpui_kit::*;
use qd_core::{Checked, DbKind, Error, Unchecked};
use rust_i18n::t;

use crate::result;
use crate::theme::{color, tokens};

/// How long the typing or the cursor rests before the statement is checked.
pub const CHECK_AFTER: Duration = Duration::from_secs(1);

static NEXT_ORIGIN: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub enum Verdict {
    /// Nothing to show: the statement is fine, or why it was not checked is not worth saying
    /// (empty, or an answer that did not come).
    Quiet,
    Error {
        error: Error,
        /// Where the server says, in the editor's text.
        token: Option<Range<usize>>,
    },
    NotChecked {
        reason: Unchecked,
        product: Option<String>,
        /// What kind of statement, for a server that cannot check it.
        words: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct Mark {
    /// The statement, in the editor's text as it is now.
    pub range: Range<usize>,
    text: String,
    pub verdict: Verdict,
    /// From a run, not a check: kept until the next run, and its tooltip says nothing of a check.
    pub ran: bool,
}

impl Mark {
    pub fn error(&self) -> Option<(&Error, Option<&Range<usize>>)> {
        match &self.verdict {
            Verdict::Error { error, token } => Some((error, token.as_ref())),
            _ => None,
        }
    }

    /// Not checked for want of a connection: checked again once there is one.
    fn waits_for_connection(&self) -> bool {
        matches!(
            self.verdict,
            Verdict::NotChecked {
                reason: Unchecked::NotConnected | Unchecked::ConnectionLost,
                ..
            }
        )
    }

    /// Where Go to Error and a click on the status bar put the cursor.
    pub fn spot(&self) -> Range<usize> {
        match &self.verdict {
            Verdict::Error {
                token: Some(token), ..
            } => token.clone(),
            _ => self.range.clone(),
        }
    }
}

/// The checks and marks of one editor.
pub struct Checks {
    origin: u64,
    marks: Vec<Mark>,
    /// The statement whose check is under way.
    asked: Option<(Range<usize>, String)>,
    /// The length of the text the ranges are for.
    len: usize,
    underline: Option<TextDecorationCollection>,
    gutter: GutterDecorationCollection,
    pub wait: Option<Task<()>>,
    pub asking: Option<Task<()>>,
}

impl Checks {
    /// The gutter keeps its strip from the start, so the text never moves when a mark comes.
    pub fn new(editor: &Entity<EditorState>, cx: &mut App) -> Self {
        let len = editor.read(cx).text().len();
        let gutter = editor.update(cx, |editor, cx| {
            editor.create_gutter_decorations_collection(Vec::new(), cx)
        });
        Self {
            origin: NEXT_ORIGIN.fetch_add(1, Ordering::Relaxed),
            marks: Vec::new(),
            asked: None,
            len,
            underline: None,
            gutter,
            wait: None,
            asking: None,
        }
    }

    /// Of `Metadata::check`: one check waits per editor.
    pub fn origin(&self) -> u64 {
        self.origin
    }

    pub fn marks(&self) -> &[Mark] {
        &self.marks
    }

    /// The mark of the statement at `statement`, as it is now.
    pub fn mark_of(&self, statement: &Range<usize>) -> Option<&Mark> {
        self.marks.iter().find(|mark| mark.range == *statement)
    }

    /// The mark of the last run's error.
    pub fn ran(&self) -> Option<&Mark> {
        self.marks.iter().find(|mark| mark.ran)
    }

    /// Whether `statement` with `text` was checked, or ran with an error, as it is now.
    pub fn knows(&self, statement: &Range<usize>, text: &str) -> bool {
        self.asked
            .as_ref()
            .is_some_and(|(range, asked)| range == statement && asked == text)
            || self.marks.iter().any(|mark| {
                mark.range == *statement && mark.text == text && !mark.waits_for_connection()
            })
    }

    pub fn ask(&mut self, statement: Range<usize>, text: String) {
        self.asked = Some((statement, text));
    }

    /// The answer for `statement`, unless its text changed while the server read it.
    pub fn answer(
        &mut self,
        (statement, text): (Range<usize>, String),
        checked: Checked,
        product: Option<String>,
        kind: DbKind,
        editor: &Entity<EditorState>,
        cx: &mut App,
    ) {
        let Some((range, asked)) = self.asked.take() else {
            return;
        };
        if range != statement || asked != text {
            self.asked = Some((range, asked));
            return;
        }
        let verdict = match checked {
            Checked::Fine => Verdict::Quiet,
            Checked::Problem { error, .. } => {
                let error = Error::Database(error);
                let token = result::error_byte(&error, &text).map(|at| {
                    let local = result::token_at(&text, at, kind);
                    range.start + local.start..range.start + local.end
                });
                Verdict::Error { error, token }
            }
            Checked::Unchecked(reason) => match reason {
                Unchecked::NotPreparable
                | Unchecked::NotConnected
                | Unchecked::ConnectionLost
                | Unchecked::TimedOut
                | Unchecked::TooLong
                | Unchecked::Password => Verdict::NotChecked {
                    reason,
                    product,
                    words: qd_sql::leading_words(&text, kind),
                },
                Unchecked::Empty
                | Unchecked::Unsupported
                | Unchecked::Replaced
                | Unchecked::Failed => Verdict::Quiet,
            },
        };
        self.put(
            Mark {
                range,
                text,
                verdict,
                ran: false,
            },
            editor,
            cx,
        );
    }

    /// The error of a run: it takes the place of the check's mark.
    pub fn ran_into(
        &mut self,
        statement: Range<usize>,
        text: String,
        error: Error,
        token: Option<Range<usize>>,
        editor: &Entity<EditorState>,
        cx: &mut App,
    ) {
        self.put(
            Mark {
                range: statement,
                text,
                verdict: Verdict::Error { error, token },
                ran: true,
            },
            editor,
            cx,
        );
    }

    fn put(&mut self, mark: Mark, editor: &Entity<EditorState>, cx: &mut App) {
        let range = mark.range.clone();
        self.marks.retain(|kept| {
            let apart = kept.range.end <= range.start || kept.range.start >= range.end;
            apart && !(mark.ran && kept.ran)
        });
        self.marks.push(mark);
        self.draw(editor, cx);
    }

    /// A run starts: the marks of the last one go.
    pub fn forget_runs(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        let before = self.marks.len();
        self.marks.retain(|mark| !mark.ran);
        if self.marks.len() != before {
            self.draw(editor, cx);
        }
    }

    /// Settings turned checks off, or the tab now speaks to another connection.
    pub fn forget_checks(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        self.wait = None;
        self.asking = None;
        self.asked = None;
        let before = self.marks.len();
        self.marks.retain(|mark| mark.ran);
        if self.marks.len() != before {
            self.draw(editor, cx);
        }
    }

    /// The text changed. A statement whose text is the same, where it was or moved by the change,
    /// keeps its mark; the others lose it at once.
    pub fn edited(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        let text = editor.read(cx).text();
        let len = text.len();
        let delta = len as isize - self.len as isize;
        self.len = len;
        let at = |range: &Range<usize>, wanted: &str| -> Option<Range<usize>> {
            // `try_slice` panics past the end rather than failing.
            let same = |range: Range<usize>| {
                (range.end <= len)
                    .then(|| text.try_slice(range.clone()).ok())
                    .flatten()
                    .is_some_and(|slice| slice == wanted)
                    .then_some(range)
            };
            same(range.clone()).or_else(|| {
                let start = range.start.checked_add_signed(delta)?;
                same(start..start + wanted.len())
            })
        };
        let before = self.marks.len();
        let mut moved = false;
        self.marks
            .retain_mut(|mark| match at(&mark.range, &mark.text) {
                Some(range) => {
                    if range != mark.range {
                        let shift = range.start as isize - mark.range.start as isize;
                        if let Verdict::Error {
                            token: Some(token), ..
                        } = &mut mark.verdict
                        {
                            *token = token.start.saturating_add_signed(shift)
                                ..token.end.saturating_add_signed(shift);
                        }
                        mark.range = range;
                        moved = true;
                    }
                    true
                }
                None => false,
            });
        if let Some((range, asked)) = self.asked.take() {
            self.asked = at(&range, &asked).map(|range| (range, asked));
        }
        // The editor moves its decorations with the text itself; only lost marks redraw.
        if self.marks.len() != before {
            self.draw(editor, cx);
        } else if moved {
            cx.notify(editor.entity_id());
        }
    }

    /// What the editor draws: the wavy lines, then the bars.
    pub fn drawn(&self, cx: &App) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
        let lines = self
            .underline
            .as_ref()
            .map(|underline| underline.get_ranges(cx))
            .unwrap_or_default();
        (lines, self.gutter.get_ranges(cx))
    }

    /// A wavy line where the server says, else a bar in the gutter along the statement.
    fn draw(&mut self, editor: &Entity<EditorState>, cx: &mut App) {
        let err = color(tokens(cx).err);
        let style = HighlightStyle {
            underline: Some(UnderlineStyle {
                color: Some(err),
                thickness: px(1.),
                wavy: true,
            }),
            ..Default::default()
        };
        let mut lines = Vec::new();
        let mut bars = Vec::new();
        for mark in &self.marks {
            match &mark.verdict {
                Verdict::Error {
                    token: Some(token), ..
                } => lines.push(TextDecoration::new(token.clone(), style)),
                Verdict::Error { token: None, .. } => {
                    bars.push(GutterDecoration::new(mark.range.clone()).with_color(err));
                }
                _ => {}
            }
        }
        match &self.underline {
            Some(underline) => underline.set(lines, cx),
            None if lines.is_empty() => {}
            None => {
                let underline = editor.update(cx, |editor, cx| {
                    editor.create_decorations_collection(lines, cx)
                });
                self.underline = Some(underline);
            }
        }
        self.gutter.set(bars, cx);
    }
}

/// The mark under the mouse: the word with a wavy line, or any line of a statement with a bar, from
/// the gutter across.
pub fn mark_under<'a>(
    marks: &'a [Mark],
    editor: &EditorState,
    position: Point<Pixels>,
    area: Bounds<Pixels>,
) -> Option<&'a Mark> {
    if marks.is_empty() || !area.contains(&position) {
        return None;
    }
    let rows = editor.visible_row_range().filter(|rows| !rows.is_empty())?;
    let lines = editor.display_map();
    let first = lines.display_row_to_buffer_line(rows.start);
    let last = lines.display_row_to_buffer_line(rows.end - 1);
    let text = editor.text();
    marks.iter().find(|mark| match mark.error() {
        Some((_, Some(token))) => editor
            .range_to_bounds(token)
            .is_some_and(|bounds| bounds.contains(&position)),
        Some((_, None)) => {
            let line = |at: usize| text.offset_to_position(at).line as usize;
            let from = line(mark.range.start).max(first);
            let to = line(mark.range.end.max(mark.range.start + 1) - 1).min(last);
            if from > to {
                return false;
            }
            let at = |offset: usize| editor.range_to_bounds(&(offset..offset));
            let top = at(text.line_start_offset(from));
            let bottom = at(text.line_end_offset(to)).or_else(|| at(text.line_start_offset(to)));
            top.zip(bottom).is_some_and(|(top, bottom)| {
                position.y >= top.top() && position.y < bottom.bottom()
            })
        }
        None => false,
    })
}

/// What the tooltip of a mark says: the error as Messages words it, with DETAIL and HINT; why there
/// is no wavy line; and, for a check, that it did not run.
pub fn tooltip_lines(
    mark: &Mark,
    product: &str,
    text: &str,
) -> Option<(String, Vec<String>, Option<String>)> {
    let (error, token) = mark.error()?;
    let mut lines: Vec<String> = result::error_detail(error)
        .map(|detail| detail.lines().map(str::to_owned).collect())
        .unwrap_or_default();
    if token.is_none() {
        lines.push(t!("check.no_spot", product = product).into());
    }
    let note = (!mark.ran).then(|| match token {
        Some(token) => {
            let (line, column) = result::line_column(text, token.start);
            t!("check.checked_at", line = line, column = column).into()
        }
        None => t!("check.checked").into(),
    });
    Some((result::error_text(error), lines, note))
}

/// Why the statement was not checked, naming the connection.
pub fn reason_text(verdict: &Verdict, connection: &str) -> Option<String> {
    let Verdict::NotChecked {
        reason,
        product,
        words,
    } = verdict
    else {
        return None;
    };
    Some(match reason {
        Unchecked::NotPreparable => t!(
            "check.cannot_check",
            product = product.as_deref().unwrap_or(connection),
            words = words.as_deref().unwrap_or("this statement")
        )
        .into(),
        Unchecked::TimedOut => t!("check.too_slow", connection = connection).into(),
        Unchecked::TooLong => t!("check.too_long").into(),
        Unchecked::Password => t!("check.password").into(),
        _ => t!("check.not_connected", connection = connection).into(),
    })
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use gpui_kit::component::input::EditorState;
    use gpui_kit::{App, AppContext as _, Entity, TestAppContext, VisualTestContext};
    use qd_core::{Checked, DbError, DbKind, Error, Unchecked};

    use super::{Checks, Verdict, reason_text, tooltip_lines};

    const TWO: &str = "select o.amout from o;\nselect o.totl from o;";

    fn editor<'a>(
        text: &str,
        cx: &'a mut TestAppContext,
    ) -> (Entity<EditorState>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(cx);
        });
        let cx = cx.add_empty_window();
        let editor = cx.update(|window, cx| {
            cx.new(|cx| {
                let mut editor = EditorState::new(window, cx).line_number(true);
                editor.set_value(text.to_owned(), window, cx);
                editor
            })
        });
        (editor, cx)
    }

    fn problem(at: u32) -> Checked {
        Checked::Problem {
            error: DbError {
                code: Some("42703".into()),
                message: "column does not exist".into(),
                detail: None,
                hint: None,
                position: Some(at),
            },
            missing_name: true,
        }
    }

    fn checked(
        checks: &mut Checks,
        text: &str,
        statement: Range<usize>,
        answer: Checked,
        editor: &Entity<EditorState>,
        cx: &mut App,
    ) {
        let asked = (statement.clone(), text[statement].to_owned());
        checks.ask(asked.0.clone(), asked.1.clone());
        checks.answer(
            asked,
            answer,
            Some("PostgreSQL".into()),
            DbKind::Postgres,
            editor,
            cx,
        );
    }

    fn replace(editor: &Entity<EditorState>, text: &str, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.set_value(text.to_owned(), window, cx)
            })
        });
    }

    #[gpui_kit::test]
    fn an_answer_for_text_that_changed_is_dropped(cx: &mut TestAppContext) {
        let (editor, cx) = editor(TWO, cx);
        let mut checks = cx.update(|_, cx| Checks::new(&editor, cx));
        let first = 0..22;
        checks.ask(first.clone(), TWO[first.clone()].to_owned());
        let typed = TWO.replacen("amout", "amoun", 1);
        replace(&editor, &typed, cx);
        cx.update(|_, cx| {
            checks.edited(&editor, cx);
            checks.answer(
                (first.clone(), TWO[first.clone()].to_owned()),
                problem(8),
                None,
                DbKind::Postgres,
                &editor,
                cx,
            );
            assert!(checks.marks().is_empty());
            assert!(!checks.knows(&first, &typed[first.clone()]));
        });
    }

    #[gpui_kit::test]
    fn typing_drops_the_marks_of_that_statement_only(cx: &mut TestAppContext) {
        let (editor, cx) = editor(TWO, cx);
        let mut checks = cx.update(|_, cx| Checks::new(&editor, cx));
        cx.update(|_, cx| {
            checked(&mut checks, TWO, 0..22, problem(8), &editor, cx);
            checked(
                &mut checks,
                TWO,
                23..44,
                Checked::Unchecked(Unchecked::Password),
                &editor,
                cx,
            );
            assert_eq!(checks.marks().len(), 2);
            let amout = 7..14;
            assert_eq!(checks.drawn(cx), (vec![amout], vec![]));
        });
        let typed = format!("  {TWO}");
        replace(&editor, &typed, cx);
        cx.update(|_, cx| {
            checks.edited(&editor, cx);
            let marks = checks.marks();
            assert_eq!(marks.len(), 2, "moved, not changed");
            assert_eq!(marks[0].error().unwrap().1, Some(&(9..16)));
            assert_eq!(&typed[9..16], "o.amout");
            assert_eq!(marks[1].range, 25..46);
        });
        let typed = typed.replacen("amout", "amou", 1);
        replace(&editor, &typed, cx);
        cx.update(|_, cx| {
            checks.edited(&editor, cx);
            let marks = checks.marks();
            assert_eq!(marks.len(), 1, "{marks:?}");
            assert_eq!(marks[0].range, 24..45);
            assert_eq!(&typed[24..45], &TWO[23..44]);
            assert_eq!(checks.drawn(cx), (vec![], vec![]));
        });
    }

    #[gpui_kit::test]
    fn a_run_takes_the_place_of_the_check(cx: &mut TestAppContext) {
        let (editor, cx) = editor(TWO, cx);
        let mut checks = cx.update(|_, cx| Checks::new(&editor, cx));
        cx.update(|_, cx| {
            checked(&mut checks, TWO, 0..22, problem(8), &editor, cx);
            let error = Error::Database(DbError {
                code: Some("42P01".into()),
                message: "relation does not exist".into(),
                detail: None,
                hint: None,
                position: None,
            });
            checks.ran_into(0..22, TWO[0..22].to_owned(), error, None, &editor, cx);
            let marks = checks.marks();
            assert_eq!(marks.len(), 1);
            assert!(marks[0].ran);
            let first = 0..22;
            assert_eq!(checks.drawn(cx), (vec![], vec![first]));
            assert!(checks.knows(&(0..22), &TWO[0..22]), "not checked again");
            let (head, lines, note) = tooltip_lines(&marks[0], "PostgreSQL", TWO).unwrap();
            assert_eq!(head, "ERROR 42P01: relation does not exist.");
            assert_eq!(lines, ["PostgreSQL does not say where in the statement."]);
            assert_eq!(note, None, "a run says nothing of a check");
            checks.forget_checks(&editor, cx);
            assert_eq!(
                checks.marks().len(),
                1,
                "Settings off keeps the marks of runs"
            );
            checks.forget_runs(&editor, cx);
            assert!(checks.marks().is_empty());
            assert_eq!(checks.drawn(cx), (vec![], vec![]));
        });
    }

    #[gpui_kit::test]
    fn not_connected_is_checked_again(cx: &mut TestAppContext) {
        let (editor, cx) = editor(TWO, cx);
        let mut checks = cx.update(|_, cx| Checks::new(&editor, cx));
        cx.update(|_, cx| {
            for reason in [Unchecked::NotConnected, Unchecked::ConnectionLost] {
                checked(
                    &mut checks,
                    TWO,
                    0..22,
                    Checked::Unchecked(reason),
                    &editor,
                    cx,
                );
                assert!(!checks.knows(&(0..22), &TWO[0..22]), "{reason:?}");
                let said = reason_text(&checks.marks()[0].verdict, "pg");
                assert_eq!(
                    said.as_deref(),
                    Some(
                        "Not checked: pg is not connected yet. Statements are checked once it is."
                    )
                );
            }
            for reason in [
                Unchecked::TimedOut,
                Unchecked::Password,
                Unchecked::NotPreparable,
            ] {
                checked(
                    &mut checks,
                    TWO,
                    0..22,
                    Checked::Unchecked(reason),
                    &editor,
                    cx,
                );
                assert!(checks.knows(&(0..22), &TWO[0..22]), "{reason:?}");
            }
            for reason in [Unchecked::Empty, Unchecked::Replaced, Unchecked::Failed] {
                checked(
                    &mut checks,
                    TWO,
                    0..22,
                    Checked::Unchecked(reason),
                    &editor,
                    cx,
                );
                assert!(
                    matches!(checks.marks()[0].verdict, Verdict::Quiet),
                    "{reason:?}"
                );
            }
        });
    }

    #[gpui_kit::test]
    fn the_tooltip_says_where_the_check_found_it(cx: &mut TestAppContext) {
        let (editor, cx) = editor(TWO, cx);
        let mut checks = cx.update(|_, cx| Checks::new(&editor, cx));
        cx.update(|_, cx| {
            checked(&mut checks, TWO, 23..44, problem(8), &editor, cx);
            let mark = &checks.marks()[0];
            assert_eq!(mark.spot(), 30..36);
            let (head, lines, note) = tooltip_lines(mark, "PostgreSQL", TWO).unwrap();
            assert_eq!(head, "ERROR 42703: column does not exist.");
            assert!(lines.is_empty(), "{lines:?}");
            assert_eq!(
                note.as_deref(),
                Some("Checked without running · Line 2, column 8")
            );
        });
    }
}
