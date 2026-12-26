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
    CollectionKind, CollectionName, CollectionSizes, DocumentCollection, DocumentIndex, KeyOrder,
    Value,
};
use qd_engine::DocumentsHandle;
use qd_store::{DocumentsPage, SavedConnection};
use rust_i18n::t;

use super::{
    DocumentsView, OF_THE_SERVER, PageShown, Problem, Stop, asked, is_answer, listed, opened,
    optional,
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

    fn index_rows(&self, options: impl Fn(&DocumentIndex) -> String) -> Vec<Vec<Value>> {
        let indexes = self.indexes.as_deref().unwrap_or_default();
        let row = |index: &DocumentIndex| {
            let options = options(index);
            let mut row = vec![
                text(&index.name),
                text(&keys_text(index)),
                yes(index.unique),
                match options.is_empty() {
                    true => Value::Null,
                    false => text(&options),
                },
            ];
            if let Some(sizes) = &self.sizes {
                let mut of = sizes.of_each_index.iter();
                let of = of.find(|(name, _)| *name == index.name);
                row.push(of.map_or(Value::Null, |(_, bytes)| text(&size(*bytes))));
            }
            row
        };
        indexes.iter().map(row).collect()
    }
}

/// `customer_id ↑, placed_at ↓`, `body text`: the kinds of index in the words of the server.
fn keys_text(index: &DocumentIndex) -> String {
    let keys = index.keys.iter().map(|key| match &key.order {
        KeyOrder::Ascending => format!("{} ↑", key.path),
        KeyOrder::Descending => format!("{} ↓", key.path),
        KeyOrder::Special(kind) => format!("{} {kind}", key.path),
    });
    keys.collect::<Vec<_>>().join(", ")
}

fn text(text: &str) -> Value {
    Value::Text(text.into())
}

impl Details {
    pub fn is_read(&self) -> bool {
        self.info.is_some()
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
        if self.properties.work.is_some() || self.deleted {
            return;
        }
        self.woken = true;
        let (name, memory) = (self.name(), self.memory.clone());
        let part = &mut self.properties;
        part.problem = None;
        let opening = part
            .documents
            .clone()
            .ok_or_else(|| connect::open_documents(saved, memory, cx));
        let task = cx.spawn_in(window, async move |this, cx| {
            let read = read_info(&this, opening, name, cx).await;
            let _ = this.update_in(cx, |this, window, cx| match read {
                Ok(info) => this.properties_came(info, window, cx),
                Err(stop) => this.stopped(DocumentsPage::Properties, stop, cx),
            });
        });
        self.properties.work = Some(Work::new(saved.name.clone(), task, cx));
        cx.notify();
    }

    fn properties_came(&mut self, info: Info, window: &mut Window, cx: &mut Context<Self>) {
        self.properties.work = None;
        self.properties.area = Area::NotLoaded;
        self.is_there();
        let texts = self
            .properties
            .documents
            .as_ref()
            .map(DocumentsHandle::texts);
        let details = &mut self.details;
        details.read_at = Some(Local::now().format("%H:%M").to_string());

        let mut names = vec!["name", "keys", "unique", "options"];
        names.extend(info.sizes.is_some().then_some("size"));
        let names = names.iter();
        let names = names.map(|key| t!(format!("documents.column.{key}")).into_owned());
        let rows = info.index_rows(|index| {
            let texts = texts.as_ref();
            texts.map_or(String::new(), |texts| texts.index_options(index))
        });
        let left = PartGrid::refresh(&mut details.indexes, names.collect(), rows, window, cx);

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
        details.info = Some(info);
        if left {
            cx.emit(PageShown);
        }
        cx.notify();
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
        });
    }
    let (from, of) = (documents.clone(), name.clone());
    let indexes = asked(this, page, cx, async move { from.indexes(&of).await }).await;
    let indexes = answer(indexes)?;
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
    let off = read.deleted || read.properties.work.is_some();
    let again = ui::listen(cx, |this: &mut MainWindow, window, cx| {
        this.run_page(window, cx)
    });
    let at = read.details.read_at.as_deref();
    Some(crate::table_tab::read_again(at, off, again, cx))
}

pub(super) fn page(
    view: &Entity<DocumentsView>,
    name: Option<&str>,
    focus: &FocusHandle,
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
            .disabled(read.deleted || part.work.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.run_page(window, cx)))
            .into_any_element();
        let id = "properties-problem";
        message::with_fix(id, Tone::Err, None, text, None, Some(retry), cx)
    });
    let collection = &read.record.collection;
    let Some(info) = &read.details.info else {
        let body = match &part.work {
            Some(work) if work.since.elapsed() >= SPIN_AFTER => {
                let what = t!("collection.what", collection = collection);
                let text = t!("properties.reading", what = what).into();
                waiting(work, text, None, cx)
            }
            Some(_) => div().into_any_element(),
            None if line.is_some() => div().into_any_element(),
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
                info.indexes.as_ref().ok().map(Vec::len),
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
    let pane = front.map(|part| pane(read, info, part, cx));
    page.child(head(icon, collection.clone(), kind.into(), facts, cx))
        .children(line)
        .child(split(
            list,
            pane.unwrap_or_else(|| div().into_any_element()),
        ))
        .into_any_element()
}

fn pane(read: &DocumentsView, info: &Info, part: Part, cx: &Context<MainWindow>) -> AnyElement {
    let details = &read.details;
    let count = match part {
        Part::Indexes => info.indexes.as_ref().ok().map(Vec::len),
        Part::Definition | Part::Json => None,
    };
    let mut head = part_head(part_name(part), count.map(tree::count_text), cx);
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
        assert_eq!(keys_text(&mixed), "at.city ↑, n ↓, body text");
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
