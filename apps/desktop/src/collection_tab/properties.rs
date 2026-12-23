//! Properties of a collection: its vectors, its payload indexes and the server's own answer, in the
//! frame of a table's Properties. Every read of the tab asks what the collection is first, so they
//! show without a request of their own; Read Again and `⌘↵` ask over the second connection.

use chrono::{DateTime, Local};
use gpui_kit::assets::IconName;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::input::EditorState;
use gpui_kit::component::table::TableEvent;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{CollectionInfo, Error, Value, VectorInfo};
use qd_store::{CollectionPage, SavedConnection};
use rust_i18n::t;

use super::{
    Area, CollectionView, PageShown, Stop, Work, area, collection_info, failure_text, gone_text,
    side_points, waiting,
};
use crate::connect;
use crate::find_bar::FindBar;
use crate::grid::Listing;
use crate::highlight;
use crate::json_layout;
use crate::properties::{
    SPIN_AFTER, facts_line, follow_listing, frame, head, listing_table, nav, nav_count, nav_item,
    part_frame, part_grid, part_head, split, text_body,
};
use crate::result::count;
use crate::result_find::ResultFind;
use crate::result_view::Table;
use crate::tree;
use crate::ui::{self, Tone, message};
use crate::visualize;
use crate::window::MainWindow;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Part {
    #[default]
    Vectors,
    Indexes,
    Json,
}

const PARTS: [Part; 3] = [Part::Vectors, Part::Indexes, Part::Json];

#[derive(Default)]
pub(super) struct About {
    part: Part,
    pub(super) work: Option<Work>,
    area: Area,
    problem: Option<SharedString>,
    read_at: Option<String>,
    vectors: Option<PartGrid>,
    indexes: Option<PartGrid>,
    json: Option<(Entity<EditorState>, Entity<FindBar>)>,
}

struct PartGrid {
    table: Table,
    rows: Vec<Vec<Value>>,
    find: Option<Entity<ResultFind>>,
    _events: Subscription,
}

impl About {
    fn grid(&self) -> Option<&PartGrid> {
        match self.part {
            Part::Vectors => self.vectors.as_ref(),
            Part::Indexes => self.indexes.as_ref(),
            Part::Json => None,
        }
    }

    pub(super) fn table(&self) -> Option<&Table> {
        self.grid().map(|grid| &grid.table)
    }

    pub(super) fn result_find(
        &mut self,
        window: &mut Window,
        cx: &mut Context<CollectionView>,
    ) -> Option<Entity<ResultFind>> {
        let grid = match self.part {
            Part::Vectors => self.vectors.as_mut(),
            Part::Indexes => self.indexes.as_mut(),
            Part::Json => None,
        }?;
        let table = grid.table.clone();
        let find = grid
            .find
            .get_or_insert_with(|| cx.new(|cx| ResultFind::new(table, window, cx)));
        Some(find.clone())
    }

    pub(super) fn find(&self) -> Option<Entity<ResultFind>> {
        self.grid()?.find.clone()
    }
}

impl CollectionView {
    /// Properties has nothing to show, and nothing is being read for it.
    pub fn is_properties_blank(&self) -> bool {
        self.info.is_none()
            && self.about.work.is_none()
            && self.about.problem.is_none()
            && self.about.area == Area::NotLoaded
    }

    pub fn properties_part(&self) -> Part {
        self.about.part
    }

    pub fn set_properties_part(&mut self, part: Part, cx: &mut Context<Self>) {
        self.about.part = part;
        cx.emit(PageShown);
        cx.notify();
    }

    /// The server's answer, while it shows.
    fn json_part(&self) -> Option<&(Entity<EditorState>, Entity<FindBar>)> {
        let json = self.about.json.as_ref();
        json.filter(|_| {
            self.record.page == CollectionPage::Properties && self.about.part == Part::Json
        })
    }

    pub fn json_editor(&self) -> Option<&Entity<EditorState>> {
        self.json_part().map(|(editor, _)| editor)
    }

    pub fn json_find(&self) -> Option<&Entity<FindBar>> {
        self.json_part().map(|(_, find)| find)
    }

    /// Load, Read Again and `⌘↵` of Properties.
    pub(super) fn read_properties(
        &mut self,
        saved: &SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.about.work.is_some() || self.deleted {
            return;
        }
        self.woken = true;
        self.about.problem = None;
        self.saved = Some(saved.clone());
        let name = self.record.collection.clone();
        let side = self.side(cx);
        let task = cx.spawn_in(window, async move |this, cx| {
            let read = async {
                let points = side_points(side).await?;
                collection_info(&this, &points, name, cx).await
            }
            .await;
            let _ = this.update(cx, |this, cx| this.properties_ended(read.err(), cx));
        });
        self.about.work = Some(self.working(task, cx));
        cx.notify();
    }

    /// What the collection is was read, by this page or by another read of the tab.
    pub(super) fn properties_came(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.about.read_at = Some(Local::now().format("%H:%M").to_string());
        self.about.problem = None;
        self.about.area = Area::NotLoaded;
        if self.record.page == CollectionPage::Properties {
            self.fill_properties(window, cx);
        }
    }

    pub(super) fn properties_ended(&mut self, stop: Option<Stop>, cx: &mut Context<Self>) {
        let Some(work) = self.about.work.take() else {
            return;
        };
        let known = self.info.is_some();
        match stop {
            None => {}
            Some(Stop::Read(Error::Cancelled)) if known => {}
            Some(Stop::Read(Error::Cancelled)) => {
                self.about.area = Area::Cancelled(work.since.elapsed());
            }
            Some(Stop::Read(error)) if tree::is_gone(&error) => {
                self.about.area = Area::Gone;
                if known {
                    let gone = gone_text(&self.record.collection, &work.name);
                    let text = format!("{gone} {}", t!("collection.gone_note"));
                    self.about.problem = Some(text.into());
                }
            }
            Some(Stop::Read(error)) => {
                let text = t!(
                    "properties.failed",
                    what = t!("collection.what", collection = self.record.collection),
                    reason = connect::reason(failure_text(&error))
                );
                self.about.problem = Some(text.into());
                if connect::is_lost(&error) {
                    self.close_side(cx);
                }
            }
            Some(Stop::NotConnected(failure)) => {
                let text = t!("connection.not_connected", reason = failure.reason);
                self.about.problem = Some(text.into());
            }
        }
        cx.notify();
    }

    /// The rows and the text of the parts; one whose rows did not change keeps its place.
    pub(super) fn fill_properties(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(info) = self.info.clone() else {
            return;
        };
        let vectors = info.vectors.iter().map(vector_row).collect();
        let indexes = info
            .indexes
            .iter()
            .map(|index| {
                vec![
                    text(&index.key),
                    text(index.kind.name()),
                    index
                        .points
                        .map_or(Value::Null, |points| text(&count(points as usize))),
                ]
            })
            .collect();
        let before = self.about.vectors.take();
        self.about.vectors = part_of(
            before,
            &["name", "kind", "size", "distance"],
            vectors,
            window,
            cx,
        );
        let before = self.about.indexes.take();
        self.about.indexes = part_of(before, &["key", "type", "points"], indexes, window, cx);

        let json = json_layout::laid_out(&info.json).unwrap_or(info.json);
        let (editor, _) = self.about.json.get_or_insert_with(|| {
            let editor = cx.new(|cx| {
                let mut editor = EditorState::new(window, cx)
                    .line_number(true)
                    .language(highlight::JSON);
                editor.set_highlighter_factory(highlight::factory(), cx);
                editor
            });
            let find = cx.new(|cx| FindBar::new(editor.clone(), false, window, cx));
            (editor, find)
        });
        if editor.read(cx).value() != json {
            editor.update(cx, |editor, cx| {
                editor.set_value(json, window, cx);
                editor.set_selected_range(0..0, cx);
            });
        }
        cx.notify();
    }
}

fn text(text: &str) -> Value {
    Value::Text(text.into())
}

fn vector_row(vector: &VectorInfo) -> Vec<Value> {
    let kind = match (vector.sparse, vector.multi) {
        (true, _) => t!("collection.vector_kind.sparse"),
        (false, true) => t!("collection.vector_kind.multi"),
        (false, false) => t!("collection.vector_kind.dense"),
    };
    vec![
        text(&visualize::vector_name(Some(vector))),
        text(&kind),
        vector.size.map_or(Value::Null, Value::UInt),
        vector.distance.as_deref().map_or(Value::Null, text),
    ]
}

/// The grid of a part, or `None` when it has no rows.
fn part_of(
    before: Option<PartGrid>,
    columns: &[&str],
    rows: Vec<Vec<Value>>,
    window: &mut Window,
    cx: &mut Context<CollectionView>,
) -> Option<PartGrid> {
    if before.as_ref().is_some_and(|grid| grid.rows == rows) {
        return before;
    }
    let focused = before.is_some_and(|grid| {
        let focus = grid.table.read(cx).focus_handle(cx);
        focus.contains_focused(window, cx)
    });
    if rows.is_empty() {
        if focused {
            cx.emit(PageShown);
        }
        return None;
    }
    let columns: Vec<String> = columns
        .iter()
        .map(|key| t!(format!("collection.column.{key}")).into_owned())
        .collect();
    let look = Listing {
        dim: vec![false; rows.len()],
        links: Vec::new(),
        picked: None,
    };
    let table = listing_table(&columns, rows.clone(), look, window, cx);
    let events = cx.subscribe(&table, |_, table, event: &TableEvent, cx| {
        follow_listing(&table, event, cx);
        cx.notify();
    });
    if focused {
        window.focus(&table.focus_handle(cx), cx);
    }
    Some(PartGrid {
        table,
        rows,
        find: None,
        _events: events,
    })
}

/// About 5 points · Status green · Created 2026-12-20 23:28, in the time of this Mac.
fn facts(info: &CollectionInfo) -> String {
    let points = info.points.map(|points| match points {
        1 => t!("collection.about_one_point").into_owned(),
        _ => t!("collection.about_points", points = count(points as usize)).into_owned(),
    });
    let status = info.status.as_ref();
    let status = status.map(|status| t!("collection.status", status = status).into_owned());
    let created = info.created.as_deref().and_then(local_time);
    let created = created.map(|at| t!("properties.created", at = at).into_owned());
    let facts: Vec<String> = [points, status, created].into_iter().flatten().collect();
    facts.join(" · ")
}

fn local_time(at: &str) -> Option<String> {
    let at = DateTime::parse_from_rfc3339(at).ok()?;
    let local = at.with_timezone(&Local);
    Some(local.format("%Y-%m-%d %H:%M").to_string())
}

fn part_name(part: Part) -> String {
    match part {
        Part::Vectors => t!("tree.vectors"),
        Part::Indexes => t!("tree.payload_indexes"),
        Part::Json => t!("collection.json"),
    }
    .into_owned()
}

/// Read Again, for the strip; none while there is nothing to read again.
pub(super) fn tools(read: &CollectionView, cx: &Context<MainWindow>) -> Option<AnyElement> {
    if read.is_properties_blank() {
        return None;
    }
    let off = read.deleted || read.about.work.is_some();
    let again = ui::listen(cx, |this: &mut MainWindow, window, cx| {
        this.run_page(window, cx)
    });
    let at = read.about.read_at.as_deref();
    Some(crate::table_tab::read_again(at, off, again, cx))
}

pub(super) fn page(
    view: &Entity<CollectionView>,
    name: Option<&str>,
    focus: &FocusHandle,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let read = view.read(cx);
    let about = &read.about;
    let page = frame("collection-page", focus, cx);
    let line = about.problem.clone().map(|text| {
        let retry = ui::button::small("properties-retry", t!("properties.retry"))
            .outline()
            .disabled(read.deleted || about.work.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.run_page(window, cx)))
            .into_any_element();
        message::with_fix(
            "properties-problem",
            Tone::Err,
            None,
            text,
            None,
            Some(retry),
            cx,
        )
    });
    let Some(info) = &read.info else {
        let body = match &about.work {
            Some(work) if work.since.elapsed() >= SPIN_AFTER => {
                let what = t!("collection.what", collection = read.record.collection);
                let text = t!("properties.reading", what = what).into();
                waiting(work, text, None, cx)
            }
            Some(_) => div().into_any_element(),
            None if line.is_some() => div().into_any_element(),
            None => area(read, about.area, name, cx),
        };
        return page.children(line).child(body).into_any_element();
    };
    let title = read.record.collection.clone();
    let kind = t!("collection.kind").into_owned();
    let facts = facts_line(facts(info)).into_any_element();
    let mut list = nav(cx);
    for part in PARTS {
        let (id, icon, count) = match part {
            Part::Vectors => ("part-vectors", IconName::Binary, Some(info.vectors.len())),
            Part::Indexes => (
                "part-payload-indexes",
                IconName::ListOrdered,
                Some(info.indexes.len()),
            ),
            Part::Json => ("part-json", IconName::Braces, None),
        };
        let name: SharedString = part_name(part).into();
        let label = match count {
            Some(count) => format!("{name} {count}").into(),
            None => name.clone(),
        };
        let view = view.clone();
        list = list.child(
            nav_item(id, icon, name, label, part == about.part, cx)
                .when_some(count, |this, count| this.child(nav_count(count, cx)))
                .on_click(move |_, _, cx| {
                    view.update(cx, |view, cx| view.set_properties_part(part, cx))
                }),
        );
    }
    page.child(head(IconName::Table2, title, kind, facts, cx))
        .children(line)
        .child(split(list, pane(read, info, cx)))
        .into_any_element()
}

fn pane(read: &CollectionView, info: &CollectionInfo, cx: &Context<MainWindow>) -> AnyElement {
    let about = &read.about;
    let count = match about.part {
        Part::Vectors => Some(info.vectors.len()),
        Part::Indexes => Some(info.indexes.len()),
        Part::Json => None,
    };
    let mut head = part_head(part_name(about.part), count.map(tree::count_text), cx);
    let body = match (about.part, about.grid(), &about.json) {
        (Part::Json, _, Some((editor, find))) => {
            let copied = editor.clone();
            head = head.child(
                ui::button::small("json-copy", t!("collection.copy_json"))
                    .outline()
                    .icon(IconName::Copy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let text = copied.read(cx).value().to_string();
                        this.copy_json(text, cx)
                    })),
            );
            text_body("collection-json", editor, find, cx)
        }
        (_, Some(grid), _) => {
            let find = grid.find.clone().filter(|find| find.read(cx).is_open());
            gpui_kit::component::v_flex()
                .size_full()
                .children(find)
                .child(part_grid(&grid.table, cx))
                .into_any_element()
        }
        (Part::Vectors, None, _) => {
            ui::empty::empty("part-empty", t!("collection.no_vectors"), None, cx).into_any_element()
        }
        (Part::Indexes, None, _) => ui::empty::empty(
            "part-empty",
            t!("collection.no_indexes"),
            Some(t!("collection.no_indexes_note").into()),
            cx,
        )
        .into_any_element(),
        (Part::Json, _, None) => div().into_any_element(),
    };
    part_frame(head, None, body)
}

#[cfg(test)]
mod tests {
    use qd_core::CollectionInfo;

    use super::{facts, local_time};

    fn info() -> CollectionInfo {
        CollectionInfo {
            name: "articles".into(),
            points: Some(50_000),
            status: Some("green".into()),
            created: None,
            vectors: Vec::new(),
            indexes: Vec::new(),
            max_limit: None,
            json: String::new(),
        }
    }

    #[test]
    fn the_header_says_what_the_server_said_and_nothing_for_the_rest() {
        assert_eq!(facts(&info()), "About 50,000 points · Status green");
        let one = CollectionInfo {
            points: Some(1),
            status: None,
            ..info()
        };
        assert_eq!(facts(&one), "About 1 point");
        let created = CollectionInfo {
            points: None,
            created: Some("2026-12-20T16:28:11.123456Z".into()),
            ..info()
        };
        let at = local_time("2026-12-20T16:28:11.123456Z").expect("a time");
        assert_eq!(facts(&created), format!("Status green · Created {at}"));
        assert_eq!(at.len(), "2026-12-20 23:28".len());
        let odd = CollectionInfo {
            created: Some("yesterday".into()),
            ..info()
        };
        assert_eq!(facts(&odd), "About 50,000 points · Status green");
    }
}
