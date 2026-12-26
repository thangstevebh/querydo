//! Follow Link…: which collection the ids of a key are in. The server keeps no relations, so the
//! user says it once, and the connection remembers it. The names come from the server; the ones
//! like the key come first.

use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{CollectionKind, CollectionName, DocumentCollection, IdFilter, path_name};
use qd_store::{LinkedKey, SavedConnection};
use rust_i18n::t;

use crate::dialog::{self, Confirm, Dismiss};
use crate::documents_tab::{Back, DocumentsView, Listed, Names};
use crate::sidebar::Connections;
use crate::theme::{ICON, TEXT_SM, color, tokens};
use crate::tree;
use crate::ui::button::Look;
use crate::ui::{self, Size, Tone};

const KEYS: &str = "QdDialog QdLink QdList";
const LIST_HEIGHT: f32 = 192.;
/// What is left of the list in a low window: three names.
const LOW_LIST_HEIGHT: f32 = 82.;

/// What the dialog asks about.
#[derive(Clone)]
pub struct LinkAsk {
    /// The tab whose connection lists the names.
    pub view: Entity<DocumentsView>,
    pub saved: SavedConnection,
    pub key: LinkedKey,
    /// Where it points now.
    pub to: Option<CollectionName>,
    /// The ids to open there; without them only the link is saved.
    pub ids: Option<IdFilter>,
    /// The tab they are followed from.
    pub from: Option<Back>,
}

pub enum LinkEvent {
    /// Saved: the connection as it is now.
    Linked(Box<SavedConnection>, CollectionName),
    /// As the server lists them now, for the tree.
    Listed(String, Vec<DocumentCollection>),
    Closed,
}

struct Choice {
    name: String,
    icon: IconName,
    near: bool,
}

pub struct LinkDialog {
    ask: LinkAsk,
    names: Names,
    choices: Vec<Choice>,
    chosen: Option<String>,
    filter: Entity<InputState>,
    pattern: String,
    /// The names are on their way.
    reading: Option<Task<()>>,
    saving: Option<Task<()>>,
    message: Option<SharedString>,
    scroll: ScrollHandle,
    focus: FocusHandle,
    _filtering: Subscription,
}

impl EventEmitter<LinkEvent> for LinkDialog {}

impl LinkDialog {
    pub fn new(ask: LinkAsk, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("link.filter")));
        let filtering = cx.subscribe(&filter, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.pattern = input.read(cx).value().trim().to_owned();
                this.keep_choice_shown();
                cx.notify();
            }
        });
        filter.update(cx, |filter, cx| filter.focus(window, cx));
        let at = ask.to.as_ref().unwrap_or(&ask.key.collection);
        let mut dialog = Self {
            names: Names::Collections(at.database.clone()),
            ask,
            choices: Vec::new(),
            chosen: None,
            filter,
            pattern: String::new(),
            reading: None,
            saving: None,
            message: None,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            _filtering: filtering,
        };
        dialog.read_names(cx);
        dialog
    }

    pub fn ask(&self) -> &LinkAsk {
        &self.ask
    }

    fn read_names(&mut self, cx: &mut Context<Self>) {
        self.choices.clear();
        self.chosen = None;
        self.message = None;
        let (names, saved) = (self.names.clone(), self.ask.saved.clone());
        let listing = self
            .ask
            .view
            .update(cx, |view, cx| view.list_names(names, &saved, cx));
        self.reading = Some(cx.spawn(async move |this, cx| {
            let listed = listing.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                match listed {
                    Ok(listed) => this.listed(listed, cx),
                    Err(reason) => this.message = Some(reason),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn listed(&mut self, listed: Listed, cx: &mut Context<Self>) {
        let now = self.ask.to.as_ref();
        match (listed, self.names.clone()) {
            (Listed::Collections(collections), Names::Collections(database)) => {
                self.choices = ranked(&self.ask.key.path, &collections);
                let now = now.filter(|to| to.database == database);
                let now = now.map(|to| to.collection.clone());
                let near = self.choices.first().filter(|choice| choice.near);
                self.chosen = now
                    .filter(|now| self.choices.iter().any(|choice| choice.name == *now))
                    .or_else(|| near.map(|choice| choice.name.clone()));
                cx.emit(LinkEvent::Listed(database, collections));
            }
            (Listed::Databases(mut databases), Names::Databases) => {
                let own = self.ask.saved.config.kind.own_databases();
                databases.sort_by_key(|name| own.contains(&name.as_str()));
                let named = databases.into_iter().map(|name| Choice {
                    name,
                    icon: IconName::Database,
                    near: false,
                });
                self.choices = named.collect();
            }
            _ => {}
        }
        self.keep_choice_shown();
    }

    /// Other Database…, Show Collections: the other list, with nothing typed.
    fn show(&mut self, names: Names, window: &mut Window, cx: &mut Context<Self>) {
        self.names = names;
        self.pattern.clear();
        self.filter.update(cx, |filter, cx| {
            filter.set_value("", window, cx);
            filter.focus(window, cx);
        });
        self.read_names(cx);
    }

    fn shown(&self) -> Vec<(&Choice, Option<Range<usize>>)> {
        let choices = self.choices.iter();
        let found = choices.map(|choice| (choice, tree::find(&choice.name, &self.pattern)));
        found
            .filter(|(_, found)| self.pattern.is_empty() || found.is_some())
            .collect()
    }

    fn place(&self) -> Option<usize> {
        let chosen = self.chosen.as_ref()?;
        let shown = self.shown();
        shown.iter().position(|(choice, _)| choice.name == *chosen)
    }

    /// A filter that hides the choice moves it to the first name it shows.
    fn keep_choice_shown(&mut self) {
        if self.place().is_none() && !self.pattern.is_empty() {
            let first = self.shown().first().map(|(choice, _)| choice.name.clone());
            self.chosen = first;
        }
        if let Some(ix) = self.place() {
            self.scroll.scroll_to_item(ix);
        }
    }

    fn choose(&mut self, name: String, cx: &mut Context<Self>) {
        self.chosen = Some(name);
        self.message = None;
        if let Some(ix) = self.place() {
            self.scroll.scroll_to_item(ix);
        }
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let last = self.shown().len().saturating_sub(1);
        let next = match (self.place(), by) {
            (_, isize::MIN) | (None, _) => 0,
            (_, isize::MAX) => last,
            (Some(at), by) => at.saturating_add_signed(by).min(last),
        };
        let name = self
            .shown()
            .get(next)
            .map(|(choice, _)| choice.name.clone());
        if let Some(name) = name {
            self.choose(name, cx);
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A name of the list before is not one of this one.
        if self.saving.is_some() || self.reading.is_some() || self.place().is_none() {
            return;
        }
        let Some(chosen) = self.chosen.clone() else {
            return;
        };
        let to = match &self.names {
            Names::Databases => return self.show(Names::Collections(chosen), window, cx),
            Names::Collections(database) => CollectionName::new(database.clone(), chosen),
        };
        let Some(store) = cx.try_global::<Connections>().map(|it| it.0.clone()) else {
            return;
        };
        let (id, key, linked) = (self.ask.saved.id, self.ask.key.clone(), to.clone());
        let saved = cx
            .background_executor()
            .spawn(async move { store.set_link(id, &key, Some(&linked)) });
        self.saving = Some(cx.spawn(async move |this, cx| {
            let saved = saved.await;
            let _ = this.update(cx, |this, cx| {
                this.saving = None;
                match saved {
                    Ok(saved) => cx.emit(LinkEvent::Linked(Box::new(saved), to)),
                    Err(error) => {
                        tracing::warn!("cannot save a link: {error}");
                        this.message = Some(t!("link.failed", reason = error).into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_choice(
        &self,
        ix: usize,
        choice: &Choice,
        found: Option<Range<usize>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = tokens(cx);
        let chosen = self.chosen.as_ref() == Some(&choice.name);
        let name: SharedString = choice.name.clone().into();
        let mark = found.map(|range| {
            let style = HighlightStyle {
                background_color: Some(color(tokens.sel_strong)),
                ..Default::default()
            };
            (range, style)
        });
        let text = StyledText::new(name.clone()).with_highlights(mark);
        let near = choice.near.then(|| {
            div()
                .flex_none()
                .text_size(px(TEXT_SM))
                .text_color(color(tokens.fg2))
                .child(t!("link.near"))
        });
        let label = match choice.near {
            true => format!("{name}, {}", t!("link.near")).into(),
            false => name.clone(),
        };
        h_flex()
            .id(("link-row", ix))
            .test_support()
            .aria_label(label)
            .aria_selected(chosen)
            .h(px(24.))
            .px(px(8.))
            .gap(px(6.))
            .when(chosen, |this| this.bg(color(tokens.sel_strong)))
            .when(!chosen, |this| {
                this.hover(|style| style.bg(color(tokens.hover)))
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.choose(name.to_string(), cx);
                if event.click_count() == 2 {
                    this.submit(window, cx);
                }
            }))
            .child(
                Icon::new(choice.icon)
                    .flex_none()
                    .size(px(ICON))
                    .text_color(color(tokens.fg2)),
            )
            .child(div().flex_1().min_w_0().truncate().child(text))
            .children(near)
            .into_any_element()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = tokens(cx);
        let shown = self.shown();
        let said = if self.reading.is_some() {
            Some(t!("link.reading"))
        } else if !shown.is_empty() || self.message.is_some() {
            None
        } else if self.pattern.is_empty() {
            Some(t!("link.none"))
        } else {
            Some(t!("link.nothing", text = self.pattern))
        };
        let said = said.map(|text| {
            let text: SharedString = text.into();
            let line = match self.reading.is_some() {
                true => ui::spinner::waiting(text.clone(), cx),
                false => div().child(text.clone()),
            };
            line.id("link-said")
                .test_support()
                .aria_label(text)
                .px(px(12.))
                .py(px(8.))
                .text_color(color(tokens.fg2))
        });
        let rows: Vec<AnyElement> = shown
            .into_iter()
            .enumerate()
            .map(|(ix, (choice, found))| self.render_choice(ix, choice, found, cx))
            .collect();
        div()
            .id("link-list")
            .test_support()
            .h(px(LIST_HEIGHT))
            .min_h(px(LOW_LIST_HEIGHT))
            .py(px(4.))
            .border_1()
            .border_color(color(tokens.line))
            .bg(color(tokens.bg))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(rows)
            .children(said)
            .into_any_element()
    }

    /// The line over the list, when that is not the collections of the tab's own database.
    fn heading(&self) -> Option<SharedString> {
        match &self.names {
            Names::Databases => Some(t!("link.databases").into()),
            Names::Collections(database) if *database == self.ask.key.collection.database => None,
            Names::Collections(database) => {
                Some(t!("link.collections_of", database = database).into())
            }
        }
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> Div {
        let databases = self.names == Names::Databases;
        let action = match (databases, &self.ask.ids) {
            (true, _) => t!("link.show_collections"),
            (false, Some(_)) => t!("link.open"),
            (false, None) => t!("link.save"),
        };
        let other = ui::button::button(
            "link-other",
            None,
            t!("link.other_database"),
            Look::Plain,
            cx,
        )
        .on_click(cx.listener(|this, _, window, cx| this.show(Names::Databases, window, cx)));
        let ready = self.saving.is_none() && self.reading.is_none() && self.place().is_some();
        dialog::footer(cx)
            .children((!databases).then(|| ui::button::off(other, self.saving.is_some())))
            .child(div().flex_1())
            .child(
                ui::button::button("link-cancel", None, t!("dialog.cancel"), Look::Plain, cx)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(LinkEvent::Closed))),
            )
            .child(ui::button::off(
                ui::button::button("link-open", None, action, Look::Primary, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                !ready,
            ))
    }
}

impl Render for LinkDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let title: SharedString = t!("link.title", key = path_name(&self.ask.key.path)).into();
        let name = &self.ask.saved.name;
        let hint: SharedString = match &self.ask.ids {
            None => t!("link.hint_key", name = name),
            Some(ids) if ids.many => t!("link.hint_many", name = name),
            Some(_) => t!("link.hint", name = name),
        }
        .into();
        let small = |id: &'static str, text: SharedString| {
            div()
                .id(id)
                .test_support()
                .flex_none()
                .aria_label(text.clone())
                .text_size(px(TEXT_SM))
                .line_height(relative(1.45))
                .text_color(color(tokens.fg2))
                .child(text)
        };
        let heading = self.heading().map(|text| small("link-of", text));
        let message = self
            .message
            .clone()
            .map(|text| ui::message::plain("link-message", Tone::Err, text, cx));
        let list = self.render_list(cx);
        let footer = self.render_footer(cx);
        dialog::panel("link-dialog", 380., cx)
            .max_h(dialog::max_height(window, cx))
            .key_context(KEYS)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.submit(window, cx)))
            .on_action(cx.listener(|_, _: &Dismiss, _, cx| cx.emit(LinkEvent::Closed)))
            .on_action(cx.listener(|this, _: &ui::Up, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &ui::Down, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &ui::First, _, cx| this.step(isize::MIN, cx)))
            .on_action(cx.listener(|this, _: &ui::Last, _, cx| this.step(isize::MAX, cx)))
            // The filter's own ↑ ↓ do nothing on one line; here they move the choice.
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if this.filter.focus_handle(cx).contains_focused(window, cx) {
                    this.step(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                if this.filter.focus_handle(cx).contains_focused(window, cx) {
                    this.step(1, cx);
                    cx.stop_propagation();
                }
            }))
            .test_support()
            .child(
                dialog::heading().flex_none().child(
                    div()
                        .id("link-title")
                        .test_support()
                        .min_w_0()
                        .truncate()
                        .aria_label(title.clone())
                        .child(title),
                ),
            )
            .child(
                dialog::body()
                    .min_h_0()
                    .child(
                        v_flex()
                            .min_h_0()
                            .gap(px(8.))
                            .child(ui::input::search(
                                &self.filter,
                                "link-filter",
                                Size::Regular,
                                cx,
                            ))
                            .children(heading)
                            .child(list),
                    )
                    .children(message.map(|message| div().flex_none().child(message)))
                    .child(small("link-hint", hint)),
            )
            .child(footer.flex_none())
            .focus_trap("link-dialog", &self.focus)
    }
}

/// The collections, those whose name is like the key first.
fn ranked(key: &[String], collections: &[DocumentCollection]) -> Vec<Choice> {
    let words = key_words(key);
    let mut ranked: Vec<(usize, Choice)> = collections
        .iter()
        .map(|collection| {
            let rank = nearness(&words, &collection.name);
            let choice = Choice {
                name: collection.name.clone(),
                icon: match collection.kind {
                    CollectionKind::View { .. } => IconName::Eye,
                    CollectionKind::Collection | CollectionKind::TimeSeries => IconName::Table2,
                },
                near: rank.is_some(),
            };
            (rank.unwrap_or(usize::MAX), choice)
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, choice)| choice).collect()
}

/// What a key may name a collection by: `customer` for `customer_id`, `customerIds` and
/// `customer.id`.
fn key_words(key: &[String]) -> Vec<Vec<String>> {
    for name in key.iter().rev() {
        let mut words = words(name);
        if matches!(words.last().map(String::as_str), Some("id" | "ids")) {
            words.pop();
        }
        let Some(last) = words.last() else {
            continue;
        };
        let cut = ["ids", "id"].iter().find_map(|end| last.strip_suffix(end));
        let cut = cut.filter(|cut| cut.len() > 2).map(str::to_owned);
        let cut = cut.map(|cut| {
            let mut words = words.clone();
            words.pop();
            words.push(cut);
            words
        });
        return [Some(words), cut].into_iter().flatten().collect();
    }
    Vec::new()
}

/// 0 for the same words, 1 when one ends with the other: `app_users` for `user_id`.
fn nearness(keys: &[Vec<String>], collection: &str) -> Option<usize> {
    let name = words(collection);
    let ranks = keys.iter().filter_map(|key| {
        let mut pairs = key.iter().rev().zip(name.iter().rev());
        let near = !name.is_empty() && pairs.all(|(one, other)| same_word(one, other));
        near.then_some(usize::from(key.len() != name.len()))
    });
    ranks.min()
}

/// `customerIDs`, `customer-ids` and `customer_ids` have the same words.
fn words(name: &str) -> Vec<String> {
    let mut words: Vec<String> = vec![String::new()];
    let mut before = ' ';
    for c in name.chars() {
        let starts = c.is_uppercase() && (before.is_lowercase() || before.is_numeric());
        if starts || !c.is_alphanumeric() {
            words.push(String::new());
        }
        if c.is_alphanumeric()
            && let Some(word) = words.last_mut()
        {
            word.extend(c.to_lowercase());
        }
        before = c;
    }
    words.retain(|word| !word.is_empty());
    words
}

/// Also when one is the plural of the other.
fn same_word(one: &str, other: &str) -> bool {
    let singulars = |word: &str| -> Vec<String> {
        let cut = |end: &str| word.strip_suffix(end).filter(|stem| stem.len() > 1);
        let mut found = vec![word.to_owned()];
        found.extend(
            [cut("s"), cut("es")]
                .into_iter()
                .flatten()
                .map(str::to_owned),
        );
        found.extend(cut("ies").map(|stem| format!("{stem}y")));
        found
    };
    let others = singulars(other);
    singulars(one).iter().any(|word| others.contains(word))
}

#[cfg(test)]
mod tests {
    use qd_core::{CollectionKind, DocumentBytes, DocumentCollection};

    use super::{Choice, ranked};

    fn order(key: &str, collections: &[&str]) -> Vec<String> {
        let key: Vec<String> = key.split('.').map(str::to_owned).collect();
        let collections: Vec<_> = collections
            .iter()
            .map(|name| DocumentCollection {
                name: (*name).to_owned(),
                kind: CollectionKind::Collection,
                capped: false,
                raw: DocumentBytes(Vec::new()),
            })
            .collect();
        let choices = ranked(&key, &collections);
        let near = |choice: &Choice| if choice.near { "*" } else { "" };
        choices
            .iter()
            .map(|choice| format!("{}{}", choice.name, near(choice)))
            .collect()
    }

    #[test]
    fn the_collection_named_like_the_key_comes_first() {
        let shop = ["app_users", "customers", "orders", "users"];
        for key in [
            "customer_id",
            "customerId",
            "customerIDs",
            "customer",
            "customers",
            "customer._id",
            "customer.id",
            "ship.customer_id",
            "customerid",
            "customerids",
            "Customer-Id",
        ] {
            assert_eq!(
                order(key, &shop),
                ["customers*", "app_users", "orders", "users"],
                "{key}"
            );
        }
        assert_eq!(
            order("user_id", &shop),
            ["users*", "app_users*", "customers", "orders"]
        );
        assert_eq!(
            order("created_by_user_id", &shop),
            ["users*", "app_users", "customers", "orders"]
        );
    }

    #[test]
    fn a_key_that_names_no_collection_changes_no_order() {
        let shop = ["admins", "orders", "s"];
        for key in ["_id", "id", "total", "ids", "paid", "status", "", "日本"] {
            assert_eq!(order(key, &shop), shop, "{key}");
        }
    }

    #[test]
    fn plurals_are_the_same_word() {
        for (key, collection) in [
            ("category_id", "categories"),
            ("address_id", "addresses"),
            ("box_id", "boxes"),
            ("branch_ids", "branches"),
            ("status_id", "statuses"),
            ("bus_id", "bus"),
            ("warehouse_id", "warehouses"),
            ("news_id", "news"),
            ("series_id", "series"),
            ("order_item_id", "orderItems"),
            ("café_id", "cafés"),
        ] {
            assert_eq!(
                order(key, &[collection]),
                [format!("{collection}*")],
                "{key}"
            );
        }
    }
}
