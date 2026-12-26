//! Points similar to one: Find Similar Points of a row puts them in Data in place of the list, with
//! a bar over the strip, and All Points brings the list back as it was, without a read. The search
//! goes over the second connection, so the list goes on where it stopped; its conditions are its
//! own and end with it.

use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use qd_core::{CollectionInfo, Error, PointId, Similar};
use qd_engine::{PointsHandle, Run, RunStatus};
use qd_store::CollectionPage;
use rust_i18n::t;
use tokio::sync::oneshot;

use super::{
    Area, CollectionView, Conditions, PageShown, ReadAgain, Sent, Shown, Stop, failure_text,
    first_points, side_points,
};
use crate::connect;
use crate::grid::Score;
use crate::result::count;
use crate::theme::{TEXT, TEXT_SM, color, tokens};
use crate::ui::toggle::Checkbox;
use crate::ui::tooltip::Tooltip;
use crate::ui::{self, Size};
use crate::visualize::{self, Picker};
use crate::window::MainWindow;

/// The driver's column of the scores.
pub(super) const SCORE: &str = "score";
const RESULTS: usize = 20;
const MOST_RESULTS: usize = 1_000;

/// Measured as a distance: the lowest score is the nearest point.
const DISTANCES: [&str; 2] = ["Euclid", "Manhattan"];

pub(super) struct SimilarPart {
    to: PointId,
    pub(super) first: First,
    /// The conditions not in the strip: the list's while Data shows the search, the search's
    /// while Visualize is in front.
    pub(super) other: Conditions,
}

/// The list, while the search is in its place.
pub(super) struct First {
    pub(super) shown: Option<Shown>,
    pub(super) left_out: Option<u64>,
    problem: Option<SharedString>,
    ties: Option<(String, usize)>,
    area: Area,
    _counting: Option<Task<()>>,
    /// Its read was stopped by the search, or its filter changed since.
    pub(super) again: bool,
}

impl First {
    pub(super) fn holds(&self, table: EntityId) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|shown| shown.table.entity_id() == table)
    }
}

#[derive(Default)]
pub(super) struct Choices {
    /// `None`: the first one.
    pub(super) vector: Option<String>,
    exact: bool,
    /// Made at the first search.
    results: Option<(Entity<InputState>, Subscription)>,
    /// Results holds no number a search takes.
    bad: bool,
}

/// The most points a search may ask of the collection.
fn most(info: Option<&CollectionInfo>) -> usize {
    info.and_then(|info| info.max_limit)
        .map_or(MOST_RESULTS, |most| most.clamp(1, MOST_RESULTS))
}

/// Results as typed: a whole number from 1 to `most`.
fn results_of(text: &str, most: usize) -> Option<usize> {
    let digits: String = text
        .chars()
        .filter(|c| !matches!(c, ',' | '_') && !c.is_whitespace())
        .collect();
    let whole = digits.bytes().all(|b| b.is_ascii_digit());
    digits
        .parse()
        .ok()
        .filter(|results| whole && (1..=most).contains(results))
}

impl CollectionView {
    /// The point the points shown are similar to.
    pub fn similar_to(&self) -> Option<&PointId> {
        self.similar.as_ref().map(|similar| &similar.to)
    }

    pub fn similar_vector(&self) -> Option<&str> {
        self.choices.vector.as_deref()
    }

    /// Why no row of the tab can be searched from.
    pub fn no_similar(&self) -> Option<SharedString> {
        let empty = self
            .info
            .as_ref()
            .is_some_and(|info| info.vectors.is_empty());
        empty.then(|| t!("similar.no_vectors").into())
    }

    /// Find Similar Points of a row, of the list or of another search: All Points goes back to
    /// the list either way.
    pub fn find_similar(&mut self, to: PointId, window: &mut Window, cx: &mut Context<Self>) {
        if self.deleted || self.record.page != CollectionPage::Data || self.no_similar().is_some() {
            return;
        }
        self.close_box(false, window, cx);
        self.close_map_menu(window, cx);
        self.begin_search(to, cx);
        self.make_results(window, cx);
        cx.emit(PageShown);
        cx.emit(ReadAgain);
        cx.notify();
    }

    /// The bar over the strip, the list put away under it unless one is there already.
    fn begin_search(&mut self, to: PointId, cx: &mut Context<Self>) {
        let problem = self.problem.take();
        let stopped = self.leave_read(cx);
        if let Some(similar) = &mut self.similar {
            similar.to = to;
            return;
        }
        let other = self.conditions(cx);
        let first = First {
            shown: self.shown.take(),
            left_out: self.left_out.take(),
            problem,
            ties: self.ties.take(),
            area: std::mem::replace(&mut self.area, Area::NotLoaded),
            _counting: self._counting.take(),
            again: stopped,
        };
        self.order = None;
        self.similar = Some(SimilarPart { to, first, other });
    }

    /// The bar as an entry of the history had it, over no points.
    pub(super) fn fill_similar(
        &mut self,
        asked: &Similar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_search(asked.to.clone(), cx);
        self.shown = None;
        self.left_out = None;
        self.ties = None;
        self.area = Area::NotLoaded;
        self._counting = None;
        self.make_results(window, cx);
        self.choices.vector = asked.vector.clone();
        self.choices.exact = asked.exact;
        self.choices.bad = false;
        if let Some((field, _)) = &self.choices.results {
            let results = asked.limit.to_string();
            field.update(cx, |field, cx| field.set_value(results, window, cx));
        }
    }

    /// All Points: the list with its conditions, its sort and its place, without a read unless
    /// one was stopped or its filter changed meanwhile.
    pub fn all_points(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.similar.is_none() {
            return;
        }
        let again = self.end_search(window, cx);
        cx.emit(PageShown);
        if again {
            cx.emit(ReadAgain);
        }
        cx.notify();
    }

    /// The list and its conditions in their place again, in Data. Whether it has to be read.
    pub(super) fn end_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.similar.is_none() {
            return false;
        }
        self.leave_read(cx);
        let Some(SimilarPart { first, other, .. }) = self.similar.take() else {
            return false;
        };
        self.close_map_menu(window, cx);
        self.put_conditions(other, window, cx);
        self.shown = first.shown;
        self.left_out = first.left_out;
        self.problem = first.problem;
        self.ties = first.ties;
        self.area = first.area;
        self._counting = first._counting;
        first.again
    }

    fn make_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.choices.results.is_some() {
            return;
        }
        let results = RESULTS.min(most(self.info.as_ref()));
        let field = cx.new(|cx| {
            let mut field = InputState::new(window, cx);
            field.set_value(results.to_string(), window, cx);
            field
        });
        let events = cx.subscribe(&field, |this, _, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => cx.emit(ReadAgain),
            InputEvent::Change if this.choices.bad => {
                this.choices.bad = false;
                this.problem = None;
                cx.notify();
            }
            _ => {}
        });
        self.choices.results = Some((field, events));
    }

    /// The search as the bar has it, or why it cannot go.
    fn asked_similar(&self, cx: &App) -> Result<Similar, SharedString> {
        let most = most(self.info.as_ref());
        let typed = match &self.choices.results {
            Some((field, _)) => field.read(cx).value(),
            None => SharedString::default(),
        };
        let vector = self
            .info
            .as_ref()
            .and_then(|info| visualize::vector_of(info, self.similar_vector()));
        match (&self.similar, results_of(&typed, most)) {
            (Some(similar), Some(limit)) => Ok(Similar {
                to: similar.to.clone(),
                vector: vector.and_then(|vector| vector.name.clone()),
                limit,
                exact: self.choices.exact,
            }),
            _ => Err(t!("similar.bad_results", most = count(most)).into()),
        }
    }

    /// Run while the similar points show.
    pub(super) fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let similar = match self.asked_similar(cx) {
            Ok(similar) => similar,
            Err(problem) => {
                self.choices.bad = true;
                self.problem = Some(problem);
                if let Some(to) = self.similar_to().cloned() {
                    self.keep_similar_to(&to);
                }
                cx.notify();
                return;
            }
        };
        let sent = Sent {
            similar: Some(similar),
            order: None,
            ..self.query(cx)
        };
        self.sent = Some(sent.clone());
        let name = self.record.collection.clone();
        let side = self.side(cx);
        let task = cx.spawn_in(window, async move |this, cx| {
            let found = found(&this, side, name, sent, cx).await;
            let _ = this.update_in(cx, |this, window, cx| match found {
                Ok((run, status)) => this.arrived(run, status, window, cx),
                Err(stop) => this.stopped(stop, cx),
            });
        });
        self.follow_work(task, cx);
    }

    /// The points of another search do not stay under the bar of one that gave none.
    fn keep_similar_to(&mut self, to: &PointId) {
        let same = |shown: &Shown| {
            let before = shown.sent.similar.as_ref();
            before.is_some_and(|before| before.to == *to)
        };
        if !self.shown.as_ref().is_some_and(same) {
            self.shown = None;
        }
    }

    /// A search ended without points. Gives why, when it is the point or its vector that is not
    /// there.
    pub(super) fn search_stopped(
        &mut self,
        stop: &Stop,
        sent: Option<&Sent>,
    ) -> Option<SharedString> {
        self.keep_similar_to(&sent?.similar.as_ref()?.to);
        let Stop::Read(error) = stop else {
            return None;
        };
        let several = self
            .info
            .as_ref()
            .is_some_and(|info| info.vectors.len() > 1);
        let text = match error {
            Error::NoSuchPoint(point) => t!("similar.no_point", point = point),
            Error::NoSuchVector { point, vector } => match vector {
                Some(vector) if several => {
                    t!("similar.no_vector_other", point = point, vector = vector)
                }
                Some(vector) => t!("similar.no_vector", point = point, vector = vector),
                None => t!("similar.no_vector_default", point = point),
            },
            _ => return None,
        };
        self.shown = None;
        Some(text.into())
    }

    /// The read of the list failed while the search is in its place.
    pub(super) fn failed_away(&mut self, error: &Error, cx: &mut Context<Self>) {
        let Some(similar) = &mut self.similar else {
            return;
        };
        if let Error::TooManyTies { key, most } = error {
            similar.first.ties = Some((key.clone(), *most));
            return;
        }
        similar.first.problem = Some(failure_text(error));
        if connect::is_lost(error) {
            connect::close_readers(self.points.take(), cx);
        }
    }

    /// What the head of the scores says of a search.
    pub(super) fn score(&self, asked: &Similar, col: usize) -> Option<Score> {
        let vector = visualize::vector_of(self.info.as_ref()?, asked.vector.as_deref())?;
        // A sparse vector names no distance: the server multiplies the weights.
        let distance = vector.distance.clone().unwrap_or_else(|| "Dot".to_owned());
        let tip = match DISTANCES.contains(&distance.as_str()) {
            true => t!("similar.lower", distance = distance),
            false => t!("similar.higher", distance = distance),
        };
        Some(Score {
            col,
            measure: distance.to_lowercase().into(),
            tip: tip.into(),
        })
    }
}

/// The points similar to one, every one the search asked for, on the second connection.
async fn found(
    this: &WeakEntity<CollectionView>,
    side: oneshot::Receiver<Result<PointsHandle, SharedString>>,
    name: String,
    sent: Sent,
    cx: &mut AsyncWindowContext,
) -> Result<(Run, RunStatus), Stop> {
    let points = side_points(side).await?;
    first_points(this, points, name, sent, cx).await
}

/// The bar over the strip: All Points, the point, then what the next Run takes.
pub fn bar(view: &Entity<CollectionView>, cx: &mut Context<MainWindow>) -> Option<AnyElement> {
    let read = view.read(cx);
    if read.deleted || read.record.page != CollectionPage::Data {
        return None;
    }
    let to: SharedString = read.similar_to()?.to_string().into();
    let tokens = tokens(cx);
    let said: SharedString = format!("{} {to}", t!("similar.to")).into();
    let vectors = read.info.as_ref().map_or(0, |info| info.vectors.len());
    let chosen = read
        .info
        .as_ref()
        .and_then(|info| visualize::vector_of(info, read.similar_vector()));
    let vector: SharedString = visualize::vector_name(chosen).into();
    let open = read.map.menu.clone();
    let results = read
        .choices
        .results
        .as_ref()
        .map(|(field, _)| field.clone());
    let (exact, bad) = (read.choices.exact, read.choices.bad);
    let database = read.database();
    let field = |text: SharedString, control: AnyElement| {
        h_flex()
            .flex_none()
            .gap(px(8.))
            .child(div().flex_none().child(text))
            .child(control)
    };
    let all = {
        let view = view.clone();
        ui::button::small("similar-all", t!("similar.all"))
            .outline()
            .icon(IconName::ArrowLeft)
            .on_click(move |_, window, cx| view.update(cx, |view, cx| view.all_points(window, cx)))
    };
    let exact = {
        let view = view.clone();
        ui::tooltip::around(
            "similar-exact-around",
            Checkbox::new(
                "similar-exact",
                t!("similar.exact"),
                exact,
                tokens.panel,
                move |_, cx| {
                    view.update(cx, |view, cx| {
                        view.choices.exact ^= true;
                        cx.notify();
                    })
                },
            ),
            Tooltip::new(
                "similar-exact-tip",
                t!("similar.exact_tip", database = database),
            )
            .max_width(320.),
        )
    };
    let vector = (vectors > 1).then(|| {
        field(
            t!("similar.vector").into(),
            visualize::picker(
                view,
                Picker::SimilarVector,
                160.,
                vector,
                None,
                false,
                open,
                cx,
            ),
        )
    });
    let results = results.map(|results| {
        let mut input = ui::input::input(&results, "similar-results", Size::Small);
        if bad {
            input = input.focus_bordered(false).border_color(color(tokens.err));
        }
        field(
            t!("similar.results").into(),
            div().w(px(64.)).child(input).into_any_element(),
        )
    });
    Some(
        h_flex()
            .id("similar-bar")
            .test_support()
            .flex_none()
            .flex_wrap()
            .min_w_0()
            .gap_x(px(16.))
            .gap_y(px(6.))
            .px(px(10.))
            .py(px(6.))
            .bg(color(tokens.panel))
            .border_b_1()
            .border_color(color(tokens.line))
            .text_size(px(TEXT_SM))
            .text_color(color(tokens.fg2))
            .whitespace_nowrap()
            .child(all)
            .child(
                h_flex()
                    .id("similar-to")
                    .test_support()
                    .aria_label(said)
                    .flex_none()
                    .gap(px(4.))
                    .text_size(px(TEXT))
                    .text_color(color(tokens.fg))
                    .child(t!("similar.to").to_string())
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(to)),
            )
            .children(vector)
            .children(results)
            .child(exact)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::{most, results_of};

    #[test]
    fn results_is_a_whole_number_the_collection_gives() {
        for (text, want) in [
            ("20", Some(20)),
            (" 1,000 ", Some(1_000)),
            ("1", Some(1)),
            ("0", None),
            ("1001", None),
            ("-5", None),
            ("+5", None),
            ("2.5", None),
            ("many", None),
            ("", None),
            ("99999999999999999999999", None),
        ] {
            assert_eq!(results_of(text, most(None)), want, "{text}");
        }
        assert_eq!(results_of("50", 50), Some(50));
        assert_eq!(results_of("51", 50), None);
    }
}
