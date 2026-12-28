//! Properties of a collection of documents: its indexes, or the stages of a view, and the server's
//! own answer about it, in the frame of a table's Properties. It reads no document, and asks over
//! a connection of its own, so a long read of Data or Pipeline does not hold it up.

use chrono::Local;
use gpui_kit::assets::IconName;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::input::EditorState;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{
    CollectionKind, CollectionName, CollectionSizes, DocumentCollection, DocumentIndex,
    IndexBuilding, IndexKey, KeyOrder, Value,
};
use qd_engine::DocumentsHandle;
use qd_store::{DocumentsPage, SavedConnection};
use rust_i18n::t;

use super::{
    DocumentsView, OF_THE_SERVER, PageShown, Problem, Stop, asked, indexes, is_answer, listed,
    opened, optional,
};
use crate::connect::{self, Opening};
use crate::find_bar::FindBar;
use crate::highlight;
use crate::properties::{
    SPIN_AFTER, facts_line, frame, head, nav, nav_count, nav_item, part_frame, part_head, split,
    text_body,
};
use crate::reader_parts::{PartGrid, PartText};
use crate::reading::{self, Area, Work, failure_text, waiting};
use crate::result::count;
use crate::result_find::ResultFind;
use crate::result_view::Table;
use crate::table_parts::{size, yes};
use crate::tree;
use crate::ui::{self, Tone, message};
use crate::window::MainWindow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Indexes,
    /// Of a view, which has no index.
    Definition,
    Json,
}

/// What the server answered, or why it did not.
type Answer<T> = Result<T, SharedString>;

struct Info {
    kind: CollectionKind,
    collection: Answer<DocumentCollection>,
    indexes: Answer<Vec<DocumentIndex>>,
    /// Not of a view, nor for a user who may not see them.
    sizes: Option<CollectionSizes>,
    /// About how many documents there are.
    documents: Option<u64>,
    /// The indexes that the server is making.
    building: Vec<IndexBuilding>,
}

#[derive(Default)]
pub(super) struct Details {
    info: Option<Info>,
    /// The part picked, which a view or a collection may not have.
    part: Option<Part>,
    read_at: Option<String>,
    indexes: Option<PartGrid>,
    definition: Option<PartText>,
    json: Option<PartText>,
}

impl Info {
    fn parts(&self) -> [Part; 2] {
        match self.kind {
            CollectionKind::View { .. } => [Part::Definition, Part::Json],
            _ => [Part::Indexes, Part::Json],
        }
    }

    /// About 1,000,000 documents · 199 MB in all: 116 MB data, 83 MB indexes · 372 B a document on
    /// average.
    fn facts(&self) -> String {
        if let CollectionKind::View { on } = &self.kind {
            let on = on.as_ref();
            return on.map_or(String::new(), |on| {
                t!("documents.view_on", name = on).into()
            });
        }
        let documents = self.documents.map(|documents| match documents {
            1 => t!("documents.about_one").into_owned(),
            _ => t!("documents.about", documents = count(documents as usize)).into_owned(),
        });
        let sizes = self.sizes.as_ref();
        let split = sizes.map(|sizes| {
            t!(
                "properties.size_split",
                total = size(sizes.data + sizes.indexes),
                data = size(sizes.data),
                indexes = size(sizes.indexes)
            )
            .into_owned()
        });
        let average = sizes.and_then(|sizes| sizes.average);
        let average = average.map(|bytes| t!("documents.average", size = size(bytes)).into_owned());
        let facts: Vec<String> = [documents, split, average].into_iter().flatten().collect();
        facts.join(" · ")
    }

    /// Of an index, where the server said.
    fn size_of(&self, index: &str) -> Option<u64> {
        let mut of = self.sizes.as_ref()?.of_each_index.iter();
        of.find(|(name, _)| name == index).map(|(_, bytes)| *bytes)
    }

    fn index_columns(&self) -> Vec<String> {
        let names = ["name", "keys", "unique", "options"].into_iter();
        let names = names.chain(self.sizes.is_some().then_some("size"));
        names
            .map(|key| t!(format!("documents.column.{key}")).into_owned())
            .collect()
    }

    fn index_rows(&self, options: impl Fn(&DocumentIndex) -> String) -> Vec<Vec<Value>> {
        let indexes = self.indexes.as_deref().unwrap_or_default();
        let row = |index: &DocumentIndex| {
            let options = options(index);
            let mut row = vec![
                text(&index.name),
                text(&keys_text(&index.keys)),
                yes(index.unique),
                match options.is_empty() {
                    true => Value::Null,
                    false => text(&options),
                },
            ];
            if self.sizes.is_some() {
                let bytes = self.size_of(&index.name);
                row.push(bytes.map_or(Value::Null, |bytes| text(&size(bytes))));
            }
            row
        };
        indexes.iter().map(row).collect()
    }
}

/// `customer_id ↑, placed_at ↓`, `body text`: the kinds of index in the words of the server.
pub fn keys_text(keys: &[IndexKey]) -> String {
    let keys = keys.iter().map(|key| match &key.order {
        KeyOrder::Ascending => format!("{} ↑", key.path),
        KeyOrder::Descending => format!("{} ↓", key.path),
        KeyOrder::Special(kind) => format!("{} {kind}", key.path),
    });
    keys.collect::<Vec<_>>().join(", ")
}

pub(super) fn text(text: &str) -> Value {
    Value::Text(text.into())
}

impl Details {
    pub fn is_read(&self) -> bool {
        self.info.is_some()
    }

    /// Those that the server answered with; none before it did.
    pub fn indexes(&self) -> &[DocumentIndex] {
        self.indexes_read().unwrap_or_default()
    }

    pub fn indexes_read(&self) -> Option<&[DocumentIndex]> {
        self.info.as_ref()?.indexes.as_deref().ok()
    }

    pub fn set_indexes(&mut self, indexes: Vec<DocumentIndex>) {
        if let Some(info) = &mut self.info {
            info.indexes = Ok(indexes);
        }
    }

    pub fn size_of_index(&self, index: &str) -> Option<u64> {
        self.info.as_ref()?.size_of(index)
    }

    pub fn documents(&self) -> Option<u64> {
        self.info.as_ref()?.documents
    }

    pub fn index_grid(&self) -> Option<&PartGrid> {
        self.indexes.as_ref()
    }

    fn part(&self) -> Option<Part> {
        let parts = self.info.as_ref()?.parts();
        Some(
            self.part
                .filter(|part| parts.contains(part))
                .unwrap_or(parts[0]),
        )
    }

    fn grid(&self) -> Option<&PartGrid> {
        let grid = self.indexes.as_ref();
        grid.filter(|_| self.part() == Some(Part::Indexes))
    }

    /// The text of the part shown.
    fn text(&self) -> Option<&PartText> {
        match self.part()? {
            Part::Indexes => None,
            Part::Definition => self.definition.as_ref(),
            Part::Json => self.json.as_ref(),
        }
    }

    pub fn table(&self) -> Option<&Table> {
        self.grid().map(|grid| &grid.table)
    }

    pub fn result_find(&mut self, window: &mut Window, cx: &mut App) -> Option<Entity<ResultFind>> {
        self.grid()?;
        Some(self.indexes.as_mut()?.result_find(window, cx))
    }

    pub fn find(&self) -> Option<Entity<ResultFind>> {
        self.grid()?.find()
    }
}

impl DocumentsView {
    /// The part of Properties that shows; `None` until it was read.
    pub fn properties_part(&self) -> Option<Part> {
        self.details.part()
    }

    pub fn set_properties_part(&mut self, part: Part, cx: &mut Context<Self>) {
        self.details.part = Some(part);
        cx.emit(PageShown);
        cx.notify();
    }

    fn shown_text(&self) -> Option<&PartText> {
        let text = self.details.text();
        text.filter(|_| self.record.page == DocumentsPage::Properties)
    }

    /// The stages of a view or the server's answer, while they show.
    pub fn text_editor(&self) -> Option<&Entity<EditorState>> {
        self.shown_text().map(|text| &text.editor)
    }

    pub fn text_find(&self) -> Option<&Entity<FindBar>> {
        self.shown_text().map(|text| &text.find)
    }

    /// Load, Read Again and `⌘↵` of Properties.
    pub fn read_properties(
        &mut self,
        saved: &SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.properties.work.is_some() || self.is_over() {
            return;
        }
        self.woken = true;
        self.indexes.read_over(saved);
        let opening = self.properties.documents.clone();
        let opening =
            opening.ok_or_else(|| connect::open_documents(saved, self.memory.clone(), cx));
        self.begin_properties(opening, window, cx);
    }

    pub(super) fn begin_properties(
        &mut self,
        opening: Result<DocumentsHandle, Opening<DocumentsHandle>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.properties.problem = None;
        let (name, server) = (self.name(), self.indexes.server());
        let task = cx.spawn_in(window, async move |this, cx| {
            let read = read_info(&this, opening, name, cx).await;
            let _ = this.update_in(cx, |this, window, cx| match read {
                Ok(info) => this.properties_came(info, window, cx),
                Err(stop) => this.stopped(DocumentsPage::Properties, stop, cx),
            });
        });
        self.properties.work = Some(Work::new(server, task, cx));
        cx.notify();
    }

    fn properties_came(&mut self, mut info: Info, window: &mut Window, cx: &mut Context<Self>) {
        self.properties.work = None;
        self.properties.area = Area::NotLoaded;
        self.is_there(cx);
        let texts = self
            .properties
            .documents
            .as_ref()
            .map(DocumentsHandle::texts);
        let details = &mut self.details;
        details.read_at = Some(Local::now().format("%H:%M").to_string());

        let (mut definition, mut json) = (None, None);
        if let (Ok(collection), Some(texts)) = (&info.collection, &texts) {
            definition = texts.definition(collection);
            json = Some(texts.json(&collection.raw));
        }
        for (part, language, text) in [
            (&mut details.definition, highlight::DOCUMENT, definition),
            (&mut details.json, highlight::JSON, json),
        ] {
            match text {
                Some(text) => PartText::refresh(part, language, text, window, cx),
                None => *part = None,
            }
        }
        let building = std::mem::take(&mut info.building);
        details.info = Some(info);
        self.found_building(building);
        self.fill_indexes(window, cx);
        self.indexes_read(window, cx);
        cx.notify();
    }

    /// The indexes as they were read, and those that the server is making.
    pub(super) fn fill_indexes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(info) = &self.details.info else {
            return;
        };
        let columns = info.index_columns();
        let texts = self.filter.texts();
        let mut rows = info
            .index_rows(|index| texts.map_or(String::new(), |texts| texts.index_options(index)));
        rows.extend(self.indexes_to_come(columns.len()));
        let rows: Vec<Vec<Value>> = rows.into_iter().map(|row| self.index_row(row)).collect();
        let work = self.index_work(&rows, cx);
        let grid = &mut self.details.indexes;
        if PartGrid::refresh_with(grid, columns, rows, work, window, cx) {
            cx.emit(PageShown);
        }
    }

    /// With those that are only being made.
    fn index_count(&self, info: &Info) -> Option<usize> {
        let read = info.indexes.as_ref().ok()?;
        let rows = self.details.indexes.as_ref();
        Some(rows.map_or(read.len(), |grid| grid.rows().len()))
    }

    pub(super) fn not_read(&self, reason: &str) -> SharedString {
        let what = t!("collection.what", collection = self.record.collection);
        let reason = connect::reason(reason);
        t!("properties.failed", what = what, reason = reason).into()
    }

    /// Open Properties of the tree.
    pub fn show_properties(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wake();
        self.set_page(DocumentsPage::Properties, window, cx);
    }
}

/// Asks one thing after another. A user may read the documents and not see what is about them, so
/// each answer stands for itself.
async fn read_info(
    this: &WeakEntity<DocumentsView>,
    opening: Result<DocumentsHandle, Opening<DocumentsHandle>>,
    name: CollectionName,
    cx: &mut AsyncWindowContext,
) -> Result<Info, Stop> {
    let page = DocumentsPage::Properties;
    let documents = opened(this, page, opening, cx).await?;
    let collection = match name.collection.starts_with(OF_THE_SERVER) {
        true => Err(t!("documents.not_listed").into()),
        false => answer(listed(this, page, &documents, &name, cx).await)?,
    };
    let kind = match &collection {
        Ok(collection) => collection.kind.clone(),
        Err(_) => {
            let known = this.update(cx, |this, _| this.kind().cloned());
            let known = known.ok().flatten();
            known.unwrap_or(CollectionKind::Collection)
        }
    };
    if let CollectionKind::View { .. } = kind {
        return Ok(Info {
            kind,
            collection,
            indexes: Ok(Vec::new()),
            sizes: None,
            documents: None,
            building: Vec::new(),
        });
    }
    let (from, of) = (documents.clone(), name.clone());
    let indexes = asked(this, page, cx, async move { from.indexes(&of).await }).await;
    let indexes = answer(indexes)?;
    // Asked after the list, which has them too: one that is ready by now is in both.
    let building = match (&kind, &indexes) {
        (CollectionKind::Collection, Ok(_)) => {
            let (from, of) = (documents.clone(), name.clone());
            let building = asked(this, page, cx, async move { from.building(&of).await }).await;
            optional(building)?.unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let (from, of) = (documents.clone(), name.clone());
    let sizes = asked(this, page, cx, async move { from.sizes(&of).await }).await;
    let sizes = optional(sizes)?;
    let about = match (&sizes, &kind) {
        (Some(sizes), _) => sizes.documents,
        // For a time series the server would count one document after another.
        (None, CollectionKind::Collection) => {
            let about = asked(this, page, cx, async move { documents.about(&name).await }).await;
            optional(about)?
        }
        _ => None,
    };
    Ok(Info {
        kind,
        collection,
        indexes,
        sizes,
        documents: about,
        building,
    })
}

fn answer<T>(asked: Result<T, Stop>) -> Result<Answer<T>, Stop> {
    match asked {
        Ok(found) => Ok(Ok(found)),
        Err(Stop::Read(error)) if is_answer(&error) => Ok(Err(failure_text(&error))),
        Err(stop) => Err(stop),
    }
}

fn part_name(part: Part) -> String {
    match part {
        Part::Indexes => t!("tree.indexes"),
        Part::Definition => t!("properties.definition"),
        Part::Json => t!("collection.json"),
    }
    .into_owned()
}

/// Read Again, for the strip; none while there is nothing to read again.
pub(super) fn tools(read: &DocumentsView, cx: &Context<MainWindow>) -> Option<AnyElement> {
    if read.is_blank() {
        return None;
    }
    let off = read.is_over() || read.properties.work.is_some();
    let again = ui::listen(cx, |this: &mut MainWindow, window, cx| {
        this.run_page(window, cx)
    });
    let at = read.details.read_at.as_deref();
    Some(crate::table_tab::read_again(at, off, again, cx))
}

/// `name`: the connection of the tab, unless that was deleted. `create` is the button that asks for
/// an index, for the head of the indexes.
pub fn page(
    view: &Entity<DocumentsView>,
    name: Option<&str>,
    focus: &FocusHandle,
    create: Option<AnyElement>,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let read = view.read(cx);
    let part = &read.properties;
    let page = frame("documents-page", focus, cx);
    let failed = match &part.problem {
        Some(Problem::Failed(text)) => Some(text.clone()),
        // The others are of documents.
        _ => None,
    };
    let line = failed.map(|text| {
        let retry = ui::button::small("properties-retry", t!("properties.retry"))
            .outline()
            .disabled(read.is_over() || part.work.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.run_page(window, cx)))
            .into_any_element();
        let id = "properties-problem";
        message::with_fix(id, Tone::Err, None, text, None, Some(retry), cx)
    });
    let failed = line.is_some();
    let gone = read.details.info.as_ref();
    let gone = gone.and_then(|_| super::gone::line(read, None, cx));
    let lines = gone.into_iter().chain(indexes::lines(read, cx));
    let line = reading::lines(lines.chain(line).collect(), cx);
    let collection = &read.record.collection;
    let Some(info) = &read.details.info else {
        let body = match &part.work {
            Some(work) if work.since.elapsed() >= SPIN_AFTER => {
                let what = t!("collection.what", collection = collection);
                let text = t!("properties.reading", what = what).into();
                waiting(work, text, None, cx)
            }
            Some(_) => div().into_any_element(),
            None if failed => div().into_any_element(),
            None => {
                let cancelled = t!("documents.cancelled_note").into();
                reading::area(part.area, collection, name, cancelled, cx)
            }
        };
        return page.children(line).child(body).into_any_element();
    };
    let (icon, kind) = match info.kind {
        CollectionKind::Collection => (IconName::Table2, t!("collection.kind")),
        CollectionKind::TimeSeries => (IconName::Table2, t!("documents.time_series")),
        CollectionKind::View { .. } => (IconName::Eye, t!("properties.kind.view")),
    };
    let facts = facts_line(info.facts()).into_any_element();
    let front = read.details.part();
    let mut list = nav(cx);
    for part in info.parts() {
        let (id, icon, count) = match part {
            Part::Indexes => (
                "part-indexes",
                IconName::ListOrdered,
                read.index_count(info),
            ),
            Part::Definition => ("part-definition", IconName::FileCode, None),
            Part::Json => ("part-json", IconName::Braces, None),
        };
        let name: SharedString = part_name(part).into();
        let label = match count {
            Some(count) => format!("{name} {count}").into(),
            None => name.clone(),
        };
        let view = view.clone();
        list = list.child(
            nav_item(id, icon, name, label, Some(part) == front, cx)
                .when_some(count, |this, count| this.child(nav_count(count, cx)))
                .on_click(move |_, _, cx| {
                    view.update(cx, |view, cx| view.set_properties_part(part, cx))
                }),
        );
    }
    let pane = front.map(|part| pane(read, info, part, create, cx));
    page.child(head(icon, collection.clone(), kind.into(), facts, cx))
        .children(line)
        .child(split(
            list,
            pane.unwrap_or_else(|| div().into_any_element()),
        ))
        .into_any_element()
}

fn pane(
    read: &DocumentsView,
    info: &Info,
    part: Part,
    create: Option<AnyElement>,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let details = &read.details;
    let count = match part {
        Part::Indexes => read.index_count(info),
        Part::Definition | Part::Json => None,
    };
    let create = create.filter(|_| part == Part::Indexes);
    let mut head = part_head(part_name(part), count.map(tree::count_text), cx).children(create);
    let empty = |title: SharedString, note| {
        ui::empty::empty("part-empty", title, note, cx).into_any_element()
    };
    let body = match (part, details.grid(), details.text()) {
        (_, _, Some(shown)) => {
            let copied = shown.editor.clone();
            head = head.child(
                ui::button::small("json-copy", t!("collection.copy_json"))
                    .outline()
                    .icon(IconName::Copy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let text = copied.read(cx).value().to_string();
                        match part {
                            Part::Definition => this.copy_definition(text, cx),
                            _ => this.copy_json(text, cx),
                        }
                    })),
            );
            text_body("collection-text", &shown.editor, &shown.find, cx)
        }
        (Part::Indexes, Some(grid), _) => div()
            .id("index-grid")
            .size_full()
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                if event.button == MouseButton::Right {
                    this.open_index_menu(event.position, window, cx);
                }
            }))
            .child(grid.body(cx))
            .into_any_element(),
        (_, Some(grid), _) => grid.body(cx),
        (Part::Indexes, ..) => match &info.indexes {
            Ok(_) => empty(t!("tree.no_indexes").into(), None),
            Err(reason) => {
                let what = t!("properties.what.indexes", relation = read.record.collection);
                let reason = connect::reason(reason.clone());
                empty(
                    t!("properties.failed", what = what, reason = reason).into(),
                    None,
                )
            }
        },
        (Part::Definition, ..) => empty(t!("documents.no_definition").into(), None),
        (Part::Json, ..) => match &info.collection {
            Ok(_) => div().into_any_element(),
            Err(reason) => empty(read.not_read(reason), None),
        },
    };
    part_frame(head, None, body)
}

#[cfg(test)]
mod tests {
    use qd_core::{CollectionKind, CollectionSizes, DocumentBytes, DocumentIndex, IndexKey};

    use super::{Info, KeyOrder, Part, Value, keys_text};

    fn info(kind: CollectionKind, sizes: Option<CollectionSizes>) -> Info {
        Info {
            kind,
            collection: Err("".into()),
            indexes: Ok(Vec::new()),
            documents: sizes.as_ref().and_then(|sizes| sizes.documents),
            sizes,
            building: Vec::new(),
        }
    }

    fn sizes(documents: Option<u64>) -> Option<CollectionSizes> {
        Some(CollectionSizes {
            documents,
            average: documents.filter(|it| *it > 0).map(|_| 372),
            data: 4_096,
            indexes: 24_576,
            of_each_index: vec![("a_1".to_owned(), 24_576)],
        })
    }

    #[test]
    fn the_header_says_what_the_server_said_and_nothing_for_the_rest() {
        let of = |documents| info(CollectionKind::Collection, sizes(documents)).facts();
        let taken = "28 KB in all: 4 KB data, 24 KB indexes";
        assert_eq!(
            of(Some(2)),
            format!("About 2 documents · {taken} · 372 B a document on average")
        );
        assert_eq!(of(Some(0)), format!("About 0 documents · {taken}"));
        assert_eq!(info(CollectionKind::TimeSeries, sizes(None)).facts(), taken);
        let mut refused = info(CollectionKind::Collection, None);
        assert_eq!(refused.facts(), "");
        refused.documents = Some(1);
        assert_eq!(refused.facts(), "About 1 document");
        let view = |on: Option<&str>| {
            let on = on.map(str::to_owned);
            info(CollectionKind::View { on }, None)
        };
        assert_eq!(view(Some("orders")).facts(), "View on orders");
        assert_eq!(view(None).facts(), "");
        assert_eq!(view(None).parts(), [Part::Definition, Part::Json]);
    }

    #[test]
    fn an_index_the_server_gave_no_size_for_has_a_blank_one() {
        let index = |name: &str, keys: &[(&str, KeyOrder)]| DocumentIndex {
            name: name.to_owned(),
            keys: keys
                .iter()
                .map(|(path, order)| IndexKey {
                    path: (*path).to_owned(),
                    order: order.clone(),
                })
                .collect(),
            unique: false,
            sparse: false,
            hidden: false,
            partial: false,
            expires_after_seconds: None,
            raw: DocumentBytes(Vec::new()),
        };
        let text = KeyOrder::Special("text".to_owned());
        let mixed = index(
            "new",
            &[
                ("at.city", KeyOrder::Ascending),
                ("n", KeyOrder::Descending),
                ("body", text),
            ],
        );
        assert_eq!(keys_text(&mixed.keys), "at.city ↑, n ↓, body text");
        let mut info = info(CollectionKind::Collection, sizes(Some(2)));
        info.indexes = Ok(vec![index("a_1", &[("a", KeyOrder::Ascending)]), mixed]);
        let last = |info: &Info| {
            let rows = info.index_rows(|_| String::new());
            let last = rows.into_iter().map(|row| row.last().unwrap().clone());
            last.collect::<Vec<_>>()
        };
        assert_eq!(last(&info), [Value::Text("24 KB".into()), Value::Null]);
    }
}
