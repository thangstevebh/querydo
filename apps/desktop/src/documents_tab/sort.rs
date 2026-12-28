//! The sort of the documents, which the server makes: a click on a head, the menu of a column, the
//! chips beside the FILTER field. A sort no index serves takes the server through the whole
//! collection, and the tab says so before the documents come.

use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::*;
use qd_core::{
    CollectionKind, CollectionName, DocumentColumn, DocumentIndex, DocumentOrder, DocumentQuery,
    path_name,
};
use qd_engine::DocumentsHandle;
use qd_store::{DocumentSort, DocumentsPage};
use rust_i18n::t;

use super::{Changed, DocumentsView, asked, optional};
use crate::collection_filter::{chip_frame, remove};
use crate::grid::Asked;
use crate::order::{self, Direction, SortBy};
use crate::reading::Stop;
use crate::result::count;
use crate::result_view::small_button;
use crate::theme::{HIT, HIT_LG};
use crate::ui::{Tone, message};
use crate::window::MainWindow;

/// A smaller collection is sorted before anyone has read the line.
const SAID_FROM: u64 = 100_000;
/// A chip shows the end of a longer name: the keys inside one object begin alike.
const CHIP_CHARS: usize = 32;

/// A sort no index serves.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Unindexed {
    keys: String,
    /// It is by one key, and no index begins with it.
    bare: bool,
    /// How many the server says the collection has.
    documents: u64,
}

impl Unindexed {
    fn new(order: &[DocumentSort], indexes: &[DocumentIndex], documents: u64) -> Self {
        let keys: Vec<String> = order.iter().map(|sort| path_name(&sort.key)).collect();
        let begins = |key: &String| {
            let first = indexes.iter().filter_map(|index| index.keys.first());
            first.into_iter().any(|first| first.path == *key)
        };
        Self {
            bare: matches!(&keys[..], [key] if !begins(key)),
            keys: keys.join(", "),
            documents,
        }
    }

    /// In place of the documents, while the first of them are on their way.
    pub fn waiting(&self) -> SharedString {
        match self.bare {
            true => t!("documents.no_index", key = self.keys),
            false => t!("documents.no_index_sorts", keys = self.keys),
        }
        .into()
    }

    fn line(&self) -> SharedString {
        let documents = count(usize::try_from(self.documents).unwrap_or(usize::MAX));
        match self.bare {
            true => t!(
                "documents.no_index_read",
                key = self.keys,
                documents = documents
            ),
            false => t!(
                "documents.no_index_sorts_read",
                keys = self.keys,
                documents = documents
            ),
        }
        .into()
    }
}

/// What the driver is asked to sort by.
pub(super) fn asked_order(order: &[DocumentSort]) -> Vec<DocumentOrder> {
    let asked = |sort: &DocumentSort| DocumentOrder {
        path: sort.key.clone(),
        descending: sort.descending,
    };
    order.iter().map(asked).collect()
}

/// The arrows of the heads.
pub(super) fn arrows(order: &[DocumentSort], columns: &[DocumentColumn]) -> Vec<SortBy> {
    let col = |key: &Vec<String>| {
        let mut columns = columns.iter();
        columns.position(|column| column.path.as_ref() == Some(key))
    };
    let arrow = |sort: &DocumentSort| Some(sort_by(col(&sort.key)?, sort.descending));
    order.iter().filter_map(arrow).collect()
}

fn sort_by(col: usize, descending: bool) -> SortBy {
    let direction = match descending {
        true => Direction::Descending,
        false => Direction::Ascending,
    };
    SortBy { col, direction }
}

/// The order after a click on the head of `key`, as [`order::clicked`] has it. A key of the order
/// may have no column.
fn clicked(order: &[DocumentSort], key: Vec<String>, shift: bool) -> Vec<DocumentSort> {
    let mut keys: Vec<Vec<String>> = order.iter().map(|sort| sort.key.clone()).collect();
    let by = order.iter().enumerate();
    let by = by.map(|(at, sort)| sort_by(at, sort.descending)).collect();
    let at = keys.iter().position(|known| *known == key);
    let at = at.unwrap_or_else(|| {
        keys.push(key);
        keys.len() - 1
    });
    let sorts = order::clicked(by, at, shift).into_iter();
    sorts
        .map(|sort| DocumentSort {
            key: keys[sort.col].clone(),
            descending: sort.direction == Direction::Descending,
        })
        .collect()
}

impl DocumentsView {
    /// A click on a head.
    pub(super) fn head_asked(&mut self, asked: Asked, cx: &mut Context<Self>) {
        let Asked::Click { col, shift } = asked else {
            return;
        };
        if let Some(key) = self.sortable(col, cx) {
            let order = clicked(&self.record.order, key, shift);
            self.set_order(order, cx);
        }
    }

    /// Sort Ascending and Sort Descending of a column's menu, by that column alone; Clear Sort
    /// (`None`) takes it out of the order.
    pub fn sort(&mut self, col: usize, direction: Option<Direction>, cx: &mut Context<Self>) {
        let Some(key) = self.sortable(col, cx) else {
            return;
        };
        let order = match direction {
            Some(direction) => vec![DocumentSort {
                key,
                descending: direction == Direction::Descending,
            }],
            None => {
                let order = self.record.order.iter();
                order.filter(|sort| sort.key != key).cloned().collect()
            }
        };
        self.set_order(order, cx);
    }

    fn sortable(&self, col: usize, cx: &App) -> Option<Vec<String>> {
        let column = self.columns(cx).into_iter().nth(col)?;
        // A sort names a key as a filter does.
        self.filter.texts()?.filter_kind(&column)?;
        column.path
    }

    fn unsort(&mut self, key: &[String], cx: &mut Context<Self>) {
        let order = self.record.order.iter();
        let order = order.filter(|sort| sort.key != key).cloned().collect();
        self.set_order(order, cx);
    }

    fn set_order(&mut self, order: Vec<DocumentSort>, cx: &mut Context<Self>) {
        if self.is_over() || self.is_saving() || order == self.record.order {
            return;
        }
        self.record.order = order;
        self.keep_sort();
        cx.emit(Changed);
        self.read_again(cx);
    }

    /// The sort of the read under way, else of the documents shown, when no index serves it. After a
    /// read that was stopped, the chips have another sort than those documents.
    pub(super) fn unindexed(&self) -> Option<&Unindexed> {
        let data = &self.data;
        let sent = match &data.work {
            Some(_) => data.sent.as_ref(),
            None => data.shown.as_ref().map(|shown| &shown.sent),
        };
        let sent = sent.filter(|sent| sent.order == self.record.order);
        sent?.unindexed.as_ref()
    }
}

/// Asks the server how it would sort before it does, which takes it a few milliseconds, and has the
/// tab say when that is by reading every document.
pub(super) async fn ask_how(
    this: &WeakEntity<DocumentsView>,
    documents: &DocumentsHandle,
    name: &CollectionName,
    query: &DocumentQuery,
    indexes: &[DocumentIndex],
    cx: &mut AsyncWindowContext,
) -> Result<(), Stop> {
    let order = this.update(cx, |this, _| {
        // For a view the server would count one document after another.
        let counted = this.kind() == Some(&CollectionKind::Collection);
        let sent = this.data.sent.as_ref().filter(|_| counted);
        sent.map(|sent| sent.order.clone())
    });
    let Some(order) = order.ok().flatten().filter(|order| !order.is_empty()) else {
        return Ok(());
    };
    let (from, of) = (documents.clone(), name.clone());
    let about = asked(this, DocumentsPage::Data, cx, async move {
        from.about(&of).await
    })
    .await;
    let Some(about) = optional(about)?.filter(|about| *about >= SAID_FROM) else {
        return Ok(());
    };
    let (from, of, query) = (documents.clone(), name.clone(), query.clone());
    let plan = asked(this, DocumentsPage::Data, cx, async move {
        from.plan(&of, query).await
    })
    .await;
    if optional(plan)?.is_some_and(|plan| plan.sorts && plan.reads_all) {
        let unindexed = Unindexed::new(&order, indexes, about);
        let _ = this.update(cx, |this, cx| {
            if let Some(sent) = &mut this.data.sent {
                sent.unindexed = Some(unindexed);
            }
            cx.notify();
        });
    }
    Ok(())
}

/// The keys the documents are sorted by, the first one first, each with its arrow and ×.
pub(super) fn chips(
    view: &Entity<DocumentsView>,
    cx: &mut Context<MainWindow>,
) -> Option<AnyElement> {
    let order = view.read(cx).record.order.clone();
    if order.is_empty() {
        return None;
    }
    let chips = order.into_iter().enumerate().map(|(at, sort)| {
        let column = path_name(&sort.key);
        let (icon, label) = match sort.descending {
            true => (
                IconName::ArrowDown,
                t!("sort.chip_descending", column = column),
            ),
            false => (
                IconName::ArrowUp,
                t!("sort.chip_ascending", column = column),
            ),
        };
        let remove_label: SharedString = t!("sort.remove", column = column).into();
        let view = view.clone();
        let id = ("documents-sort", at).into();
        chip_frame(id, icon, short(&column).into(), cx)
            .aria_label(SharedString::from(label.into_owned()))
            .child(remove(
                ("documents-sort-remove", at).into(),
                remove_label,
                move |_, _, cx| view.update(cx, |view, cx| view.unsort(&sort.key, cx)),
            ))
    });
    let chips: Vec<_> = chips.collect();
    let row = h_flex()
        .flex_none()
        .flex_wrap()
        .max_w(relative(0.5))
        .gap(px(6.))
        // In the middle of the field on one line.
        .py(px((HIT_LG - HIT) / 2.));
    Some(row.children(chips).into_any_element())
}

fn short(name: &str) -> String {
    let chars = name.chars().count();
    match name.char_indices().nth(chars.saturating_sub(CHIP_CHARS)) {
        Some((at, _)) if at > 0 => format!("…{}", &name[at..]),
        _ => name.to_owned(),
    }
}

/// Under the documents, from the click on: the server reads them all. Over them it would move the
/// heads away from the pointer that clicked one.
pub(super) fn unindexed_line(
    unindexed: &Unindexed,
    view: &Entity<DocumentsView>,
    cx: &Context<MainWindow>,
) -> AnyElement {
    let view = view.clone();
    let clear = small_button("documents-clear-sort", None, t!("sort.clear").into(), cx)
        .on_click(move |_, _, cx| view.update(cx, |view, cx| view.set_order(Vec::new(), cx)));
    message::with_fix(
        "documents-unindexed",
        Tone::Warn,
        None,
        unindexed.line(),
        None,
        Some(clear.into_any_element()),
        cx,
    )
}

#[cfg(test)]
mod tests {
    use qd_core::{DocumentBytes, DocumentColumn, DocumentIndex, IndexKey, KeyOrder};
    use qd_store::DocumentSort;

    use super::{CHIP_CHARS, Unindexed, arrows, clicked, short, sort_by};

    fn key(name: &str) -> Vec<String> {
        name.split('.').map(str::to_owned).collect()
    }

    /// `-total, address.city`
    fn order(text: &str) -> Vec<DocumentSort> {
        let sort = |word: &str| DocumentSort {
            key: key(word.trim_start_matches('-')),
            descending: word.starts_with('-'),
        };
        let words = text.split(", ").filter(|word| !word.is_empty());
        words.map(sort).collect()
    }

    #[test]
    fn a_click_sorts_by_one_key_and_shift_by_more() {
        for (before, name, shift, after) in [
            ("", "total", false, "total"),
            ("total", "total", false, "-total"),
            ("-total", "total", false, ""),
            ("-total, status", "address.city", false, "address.city"),
            ("-total", "status", true, "-total, status"),
            ("-total, status", "total", true, "status"),
            ("total, status", "total", true, "-total, status"),
            ("-total, status", "status", false, "-status"),
            ("", "a", true, "a"),
        ] {
            let now = clicked(&order(before), key(name), shift);
            assert_eq!(now, order(after), "{name} after {before:?}");
        }
    }

    #[test]
    fn an_arrow_stands_at_the_column_of_its_key() {
        let column = |path: Option<Vec<String>>| DocumentColumn {
            path,
            type_name: String::new(),
            indexed: false,
        };
        let columns = [
            column(Some(vec!["a.b".into()])),
            column(Some(key("a.b"))),
            column(None),
        ];
        // `gone` has no column.
        let arrows = arrows(&order("-gone, -a.b"), &columns);
        assert_eq!(arrows, [sort_by(1, true)]);
    }

    fn index(keys: &[&str]) -> DocumentIndex {
        let key = |path: &&str| IndexKey {
            path: (*path).to_owned(),
            order: KeyOrder::Ascending,
        };
        DocumentIndex {
            name: keys.join("_"),
            keys: keys.iter().map(key).collect(),
            unique: false,
            sparse: false,
            hidden: false,
            partial: false,
            expires_after_seconds: None,
            raw: DocumentBytes(Vec::new()),
        }
    }

    #[test]
    fn the_line_says_which_key_has_no_index() {
        let indexes = [index(&["_id"]), index(&["customer_id", "status"])];
        let said = |by: &str| Unindexed::new(&order(by), &indexes, 1_000_000);
        assert_eq!(
            said("-total").line(),
            "total has no index, so the server reads all 1,000,000 documents to sort them."
        );
        assert_eq!(
            said("address.city").waiting(),
            "No index on address.city: the server reads the whole collection."
        );
        // An index holds the key, and cannot sort by it.
        assert!(said("status").bare);
        assert_eq!(
            said("customer_id").waiting(),
            "No index sorts by customer_id: the server reads the whole collection."
        );
        assert_eq!(
            said("customer_id, -total").line(),
            "No index sorts by customer_id, total, so the server reads all 1,000,000 documents to sort them."
        );
    }

    #[test]
    fn a_long_name_shows_its_end() {
        assert_eq!(short("total"), "total");
        assert_eq!(short(&"é".repeat(CHIP_CHARS)), "é".repeat(CHIP_CHARS));
        let long = format!("shipping_address.{}", "x".repeat(CHIP_CHARS));
        assert_eq!(short(&long), format!("…{}", "x".repeat(CHIP_CHARS)));
    }
}
