//! Drop Index…: what the collection loses with it, the command, and the one that makes the index
//! again. On production the user types the name of the index first.

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use qd_core::{DocumentIndex, KeyOrder};
use qd_store::{Environment, SavedConnection};
use rust_i18n::t;

use crate::dialog::{self, Confirm, Dismiss};
use crate::documents_tab::{DocumentsView, IndexFacts, ReviewedDrop, keys_text};
use crate::environments;
use crate::index_dialog::about;
use crate::theme::{self, color, tokens};
use crate::ui::button::Look;
use crate::ui::{self, Size, Tone};

const WIDTH: f32 = 600.;

#[derive(Clone)]
pub struct DropIndexAsk {
    /// The tab of the collection.
    pub view: Entity<DocumentsView>,
    pub saved: SavedConnection,
    /// The environment of the connection, when that counts as production.
    pub production: Option<Environment>,
    pub index: DocumentIndex,
}

pub enum DropIndexDialogEvent {
    /// The command is on its way, and the tab says what came of it.
    Started,
    Closed,
}

enum Stage {
    /// The commands are not known before there is a connection; dropping it stops the wait.
    Looking {
        _task: Task<()>,
    },
    Review(ReviewedDrop),
    /// It can't be dropped.
    Said(SharedString),
}

pub struct DropIndexDialog {
    ask: DropIndexAsk,
    /// `shop.orders`.
    name: SharedString,
    stage: Stage,
    /// Where the name of the index is typed, on production.
    typed: Option<Entity<InputState>>,
    /// Why it did not begin.
    refused: Option<SharedString>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    _events: Vec<Subscription>,
}

impl EventEmitter<DropIndexDialogEvent> for DropIndexDialog {}

impl DropIndexDialog {
    pub fn new(ask: DropIndexAsk, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // The size and the number of documents may come while the dialog is open.
        let mut events = vec![cx.observe(&ask.view, |_, _, cx| cx.notify())];
        let typed = ask.production.is_some().then(|| {
            let field = cx.new(|cx| InputState::new(window, cx));
            field.update(cx, |field, cx| field.focus(window, cx));
            events.push(cx.subscribe(&field, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.refused = None;
                    cx.notify();
                }
            }));
            field
        });
        let (index, production) = (ask.index.clone(), ask.production.is_some());
        let looking = ask.view.update(cx, |view, cx| {
            view.review_drop(index, production, &ask.saved, cx)
        });
        let task = cx.spawn(async move |this, cx| {
            let looked = looking.await;
            let _ = this.update(cx, |this, cx| {
                this.stage = match looked {
                    Ok(reviewed) => Stage::Review(reviewed),
                    Err(why) => Stage::Said(why),
                };
                cx.notify();
            });
        });
        Self {
            name: ask.view.read(cx).name().to_string().into(),
            stage: Stage::Looking { _task: task },
            typed,
            refused: None,
            focus,
            scroll: ScrollHandle::new(),
            _events: events,
            ask,
        }
    }

    pub fn name_field(&self) -> Option<&Entity<InputState>> {
        self.typed.as_ref()
    }

    fn is_agreed(&self, cx: &App) -> bool {
        let typed = self.typed.as_ref();
        typed.is_none_or(|field| field.read(cx).value() == self.ask.index.name)
    }

    /// `Enter` drops nothing: that takes a click, or `Tab` and `Space`.
    fn confirm(&mut self, cx: &mut Context<Self>) {
        if matches!(self.stage, Stage::Said(_)) {
            cx.emit(DropIndexDialogEvent::Closed);
        }
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Stage::Review(reviewed) = &self.stage else {
            return;
        };
        if !self.is_agreed(cx) {
            return;
        }
        let typed = self.typed.as_ref().map(|field| field.read(cx).value());
        let began = self.ask.view.update(cx, |view, cx| {
            view.drop_index(reviewed, typed.as_deref(), &self.ask.saved, window, cx)
        });
        match began {
            Ok(()) => cx.emit(DropIndexDialogEvent::Started),
            Err(why) => {
                self.refused = Some(why);
                cx.notify();
            }
        }
    }

    fn copy(&self, cx: &mut Context<Self>) {
        if let Stage::Review(reviewed) = &self.stage {
            let command = reviewed.plan.command().to_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(command));
        }
    }
}

/// What is lost with `index`, and what it takes to have it back.
fn loses(index: &DocumentIndex, facts: &IndexFacts) -> String {
    let Some(first) = index.keys.first() else {
        return comes_back(facts.documents);
    };
    let of = |kind: &str| {
        let mut keys = index.keys.iter();
        keys.any(|key| matches!(&key.order, KeyOrder::Special(order) if order == kind))
    };
    // A search goes by an index only from its first key on, and only by one that has every
    // document.
    let stands_in = facts.others.iter().find(|other| {
        let whole = !other.partial && !other.sparse && !other.hidden;
        let same = other.keys.first().is_some_and(|key| {
            key.path == first.path && !matches!(key.order, KeyOrder::Special(_))
        });
        whole && same
    });
    let searches = if index.hidden {
        t!("indexes.loses_hidden")
    } else if of("text") {
        t!("indexes.loses_text")
    } else if of("2dsphere") || of("2d") {
        t!("indexes.loses_places", key = first.path)
    } else if let Some(other) = stands_in {
        t!("indexes.loses_little", key = first.path, other = other.name)
    } else {
        t!("indexes.loses_searches", key = first.path)
    };
    let mut said = vec![searches.into_owned()];
    if index.unique {
        said.push(t!("indexes.loses_unique").into());
    }
    if index.expires_after_seconds.is_some() {
        said.push(t!("indexes.loses_expiry").into());
    }
    said.push(comes_back(facts.documents));
    said.join(" ")
}

fn comes_back(documents: Option<u64>) -> String {
    match documents {
        Some(documents) => t!("indexes.comes_back", documents = about(documents)).into(),
        None => t!("indexes.comes_back_whole").into(),
    }
}

impl Render for DropIndexDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let index = &self.ask.index;
        let title: SharedString =
            t!("indexes.drop_this", index = index.name, name = self.name).into();
        let badge = self.ask.production.as_ref().map(|environment| {
            let Environment { label, color, .. } = environment;
            (label.clone().into(), environments::badge(label, *color, cx))
        });
        let place = t!("bulk.place", place = self.ask.saved.name);
        dialog::panel("drop-index-dialog", WIDTH, cx)
            .max_h(dialog::max_height(window, cx))
            .key_context(dialog::CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Confirm, _, cx| this.confirm(cx)))
            .on_action(cx.listener(|_, _: &Dismiss, _, cx| cx.emit(DropIndexDialogEvent::Closed)))
            .test_support()
            .aria_label(title.clone())
            .child(
                dialog::title(IconName::Trash, Some(tokens(cx).err), title.clone())
                    .id("drop-index-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(dialog::explanation_with(
                "drop-index-place",
                &place,
                badge,
                cx,
            ))
            .child(self.body(cx))
            .child(self.footer(cx))
            .focus_trap("drop-index-dialog", &self.focus)
    }
}

impl DropIndexDialog {
    fn body(&self, cx: &mut Context<Self>) -> Div {
        let index = &self.ask.index;
        let facts = self.ask.view.read(cx).index_facts(&index.name);
        let mut rows = vec![(t!("indexes.keys").into(), keys_text(&index.keys).into())];
        if let Some(size) = &facts.size {
            rows.push((t!("indexes.size").into(), size.clone().into()));
        }
        let mut read = v_flex()
            .gap(px(10.))
            .child(dialog::facts("drop-index-facts", rows, cx));
        let lost = loses(index, &facts).into();
        let lost = ui::message::plain("drop-index-lost", Tone::Warn, lost, cx);
        read = match &self.stage {
            Stage::Looking { .. } => {
                let text: SharedString = t!("status.connecting").into();
                let line = ui::spinner::waiting(text.clone(), cx);
                let line = line.id("drop-index-looking").test_support();
                read.child(lost).child(line.aria_label(text))
            }
            Stage::Said(_) => read,
            Stage::Review(reviewed) => {
                let command: SharedString = reviewed.plan.command().to_owned().into();
                let again: SharedString = reviewed.plan.again().to_owned().into();
                let again = v_flex()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_color(color(tokens(cx).fg2))
                            .child(t!("indexes.create_again")),
                    )
                    .child(dialog::whole_commands("drop-index-again", again, cx));
                read.child(dialog::whole_commands("drop-index-command", command, cx))
                    .child(lost)
                    .child(again)
            }
        };
        let (name, why) = match &self.stage {
            Stage::Said(why) => (None, Some(why.clone())),
            // Also before the commands are there: the field keeps the focus.
            _ => (self.typed.as_ref(), self.refused.clone()),
        };
        let name = name.map(|field| {
            let label = t!("bulk.type_name", name = index.name);
            h_flex()
                .flex_none()
                .gap(px(10.))
                .child(dialog::marked("drop-index-type-name", &label, cx))
                .child(
                    ui::input::input(field, "drop-index-name", Size::Regular)
                        .font_family(theme::code_font(cx))
                        .flex_1(),
                )
        });
        let why = why.map(|why| ui::message::plain("drop-index-error", Tone::Err, why, cx));
        dialog::body()
            .min_h_0()
            .child(dialog::scrolling("drop-index-body", &self.scroll, read))
            .children(name)
            .children(why)
    }

    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let button = |id, icon, label: std::borrow::Cow<'static, str>, look| {
            ui::button::button(id, icon, label, look, cx)
        };
        let footer = dialog::footer(cx);
        if matches!(self.stage, Stage::Said(_)) {
            let close = button("drop-index-close", None, t!("bulk.close"), Look::Primary)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(DropIndexDialogEvent::Closed)));
            return footer.child(div().flex_1()).child(close);
        }
        let ready = matches!(self.stage, Stage::Review(_));
        let copy = button(
            "drop-index-copy",
            Some(IconName::Copy),
            t!("result.copy"),
            Look::Plain,
        )
        .on_click(cx.listener(|this, _, _, cx| this.copy(cx)));
        let cancel = button("drop-index-cancel", None, t!("dialog.cancel"), Look::Plain)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(DropIndexDialogEvent::Closed)));
        let label = match &self.ask.production {
            Some(environment) => t!("indexes.drop_in", environment = environment.name),
            None => t!("indexes.drop_button"),
        };
        let run = button("drop-index-run", None, label, Look::Danger)
            .on_click(cx.listener(|this, _, window, cx| this.run(window, cx)));
        footer
            .child(ui::button::off(copy, !ready))
            .child(div().flex_1())
            .child(cancel)
            .child(ui::button::off(run, !ready || !self.is_agreed(cx)))
    }
}

#[cfg(test)]
mod tests {
    use qd_core::{DocumentBytes, DocumentIndex, IndexKey, KeyOrder};

    use super::loses;
    use crate::documents_tab::IndexFacts;

    fn index(name: &str, keys: &[(&str, KeyOrder)]) -> DocumentIndex {
        let keys = keys.iter().map(|(path, order)| IndexKey {
            path: (*path).to_owned(),
            order: order.clone(),
        });
        DocumentIndex {
            name: name.to_owned(),
            keys: keys.collect(),
            unique: false,
            sparse: false,
            hidden: false,
            partial: false,
            expires_after_seconds: None,
            raw: DocumentBytes(Vec::new()),
        }
    }

    fn beside(others: Vec<DocumentIndex>) -> IndexFacts {
        IndexFacts {
            size: None,
            documents: Some(1_000_000),
            others,
        }
    }

    const BACK: &str =
        "To bring the index back, the server has to read about 1,000,000 documents again.";

    #[test]
    fn the_warning_says_which_searches_get_slow() {
        let customer = index("customer_id_1", &[("customer_id", KeyOrder::Ascending)]);
        assert_eq!(
            loses(&customer, &beside(Vec::new())),
            format!(
                "No documents are deleted, but searches on customer_id will read the whole \
                 collection. {BACK}"
            )
        );
        let unknown = IndexFacts::default();
        let said = loses(&customer, &unknown);
        assert!(
            said.ends_with("the server has to read the whole collection again."),
            "{said}"
        );
    }

    #[test]
    fn another_index_that_begins_with_the_key_stands_in() {
        let customer = index("customer_id_1", &[("customer_id", KeyOrder::Ascending)]);
        let wider = index(
            "by_customer",
            &[
                ("customer_id", KeyOrder::Descending),
                ("placed_at", KeyOrder::Ascending),
            ],
        );
        let second = index(
            "status_1_customer_id_1",
            &[
                ("status", KeyOrder::Ascending),
                ("customer_id", KeyOrder::Ascending),
            ],
        );
        let said = loses(&customer, &beside(vec![second.clone(), wider.clone()]));
        assert!(
            said.contains("Searches on customer_id can use by_customer instead."),
            "{said}"
        );
        let slow = |other: DocumentIndex| {
            let said = loses(&customer, &beside(vec![other]));
            assert!(said.contains("will read the whole collection"), "{said}");
        };
        slow(second);
        slow(DocumentIndex {
            partial: true,
            ..wider.clone()
        });
        slow(DocumentIndex {
            sparse: true,
            ..wider.clone()
        });
        slow(DocumentIndex {
            hidden: true,
            ..wider
        });
        let hashed = [("customer_id", KeyOrder::Special("hashed".into()))];
        slow(index("customer_id_hashed", &hashed));
    }

    #[test]
    fn a_rule_that_goes_with_the_index_is_named() {
        let mut email = index("email_1", &[("email", KeyOrder::Ascending)]);
        email.unique = true;
        email.expires_after_seconds = Some(0);
        let said = loses(&email, &beside(Vec::new()));
        assert!(
            said.contains("no longer refuse documents with the same values"),
            "{said}"
        );
        assert!(
            said.contains("no longer delete documents after a time"),
            "{said}"
        );
        let words = index("words", &[("body", KeyOrder::Special("text".into()))]);
        let said = loses(&words, &beside(Vec::new()));
        assert!(said.contains("$text"), "{said}");
        let places = index(
            "at_2dsphere",
            &[("at", KeyOrder::Special("2dsphere".into()))],
        );
        let said = loses(&places, &beside(Vec::new()));
        assert!(said.contains("$near"), "{said}");
        let mut hidden = index("old_1", &[("old", KeyOrder::Ascending)]);
        hidden.hidden = true;
        let said = loses(&hidden, &beside(Vec::new()));
        assert!(said.contains("hidden"), "{said}");
    }
}
