//! Drop Collection… and Drop View…: what goes with it, what stays without it, and the command. A
//! collection takes its name typed first, on every connection; a view has no documents to lose.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use qd_core::{CollectionKind, CollectionName, CollectionSizes, ViewsOn};
use qd_engine::{AskedCollection, CollectionDropError, CollectionDropPlan, DocumentsHandle};
use qd_store::{Environment, SavedConnection};
use rust_i18n::t;

use crate::bridge::EngineBridge;
use crate::dialog::{self, Confirm, Dismiss};
use crate::environments;
use crate::result::count;
use crate::table_parts::size;
use crate::theme::{self, tokens};
use crate::ui::button::Look;
use crate::ui::{self, Size, Tone};

const WIDTH: f32 = 600.;
const VIEW_WIDTH: f32 = 480.;
/// Of a list of names in a sentence, those said.
const NAMED: usize = 5;

#[derive(Clone)]
pub struct DropCollectionAsk {
    pub saved: SavedConnection,
    /// The environment of the connection, when that counts as production.
    pub production: Option<Environment>,
    pub name: CollectionName,
    /// As the tree read it.
    pub kind: CollectionKind,
    /// The documents with edits in the tab of the collection.
    pub unsaved: usize,
}

pub enum DropCollectionDialogEvent {
    /// The user agreed: the plan, and the name typed.
    Drop(DocumentsHandle, Arc<CollectionDropPlan>, Option<String>),
    /// The server has no such collection.
    Gone,
    Closed,
}

enum Stage {
    /// The server is asked what goes with it; dropping it stops the wait.
    Looking { _task: Task<()> },
    Review {
        documents: DocumentsHandle,
        plan: Arc<CollectionDropPlan>,
    },
    /// The command is on its way, and can't be called back.
    Dropping { plan: Arc<CollectionDropPlan> },
    /// It was not dropped, or can't be.
    Said(SharedString),
}

pub struct DropCollectionDialog {
    ask: DropCollectionAsk,
    stage: Stage,
    /// Where the name of the collection is typed; none for a view.
    typed: Option<(Entity<InputState>, Subscription)>,
    focus: FocusHandle,
    scroll: ScrollHandle,
}

impl EventEmitter<DropCollectionDialogEvent> for DropCollectionDialog {}

type Connecting = Task<Result<DocumentsHandle, SharedString>>;

impl DropCollectionDialog {
    pub fn new(
        ask: DropCollectionAsk,
        connecting: Connecting,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let asked = AskedCollection {
            name: ask.name.clone(),
            server: ask.saved.name.clone(),
        };
        let task = cx.spawn_in(window, async move |this, cx| {
            let looked = look(&this, connecting, asked, cx).await;
            let _ = this.update_in(cx, |this, window, cx| this.looked(looked, window, cx));
        });
        let mut this = Self {
            stage: Stage::Looking { _task: task },
            typed: None,
            focus,
            scroll: ScrollHandle::new(),
            ask,
        };
        this.ask_name(!this.is_view(), window, cx);
        this
    }

    pub fn name_field(&self) -> Option<&Entity<InputState>> {
        self.typed.as_ref().map(|(field, _)| field)
    }

    fn is_view(&self) -> bool {
        matches!(self.kind(), CollectionKind::View { .. })
    }

    fn kind(&self) -> &CollectionKind {
        match &self.stage {
            Stage::Review { plan, .. } | Stage::Dropping { plan } => plan.kind(),
            Stage::Looking { .. } | Stage::Said(_) => &self.ask.kind,
        }
    }

    fn ask_name(&mut self, asks: bool, window: &mut Window, cx: &mut Context<Self>) {
        if asks == self.typed.is_some() {
            return;
        }
        self.typed = asks.then(|| {
            let field = cx.new(|cx| InputState::new(window, cx));
            field.update(cx, |field, cx| field.focus(window, cx));
            let typing = cx.subscribe(&field, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            });
            (field, typing)
        });
        if self.typed.is_none() {
            window.focus(&self.focus, cx);
        }
    }

    fn looked(
        &mut self,
        looked: Result<(DocumentsHandle, Arc<CollectionDropPlan>), NotDropped>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match looked {
            Ok((documents, plan)) => {
                let asks = plan.name_to_type().is_some();
                self.stage = Stage::Review { documents, plan };
                self.ask_name(asks, window, cx);
                cx.notify();
            }
            Err(why) => {
                if why.is_gone() {
                    cx.emit(DropCollectionDialogEvent::Gone);
                }
                self.not_dropped(&why, window, cx);
            }
        }
    }

    /// The plan can't run again: Drop Collection… of the tree looks anew.
    pub fn not_dropped(&mut self, why: &NotDropped, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Said(why.text());
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn is_agreed(&self, cx: &App) -> bool {
        let field = self.name_field();
        field.is_none_or(|field| field.read(cx).value() == self.ask.name.collection)
    }

    /// `Enter` drops nothing: that takes a click, or `Tab` and `Space`.
    fn confirm(&mut self, cx: &mut Context<Self>) {
        if matches!(self.stage, Stage::Said(_)) {
            cx.emit(DropCollectionDialogEvent::Closed);
        }
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        let Stage::Review { documents, plan } = &self.stage else {
            return;
        };
        if !self.is_agreed(cx) {
            return;
        }
        let (documents, plan) = (documents.clone(), Arc::clone(plan));
        let typed = self.name_field();
        let typed = typed.map(|field| field.read(cx).value().to_string());
        self.stage = Stage::Dropping {
            plan: Arc::clone(&plan),
        };
        cx.emit(DropCollectionDialogEvent::Drop(documents, plan, typed));
        cx.notify();
    }

    fn copy(&self, cx: &mut Context<Self>) {
        if let Some(plan) = self.plan() {
            let command = plan.command().to_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(command));
        }
    }

    fn plan(&self) -> Option<&CollectionDropPlan> {
        match &self.stage {
            Stage::Review { plan, .. } | Stage::Dropping { plan } => Some(plan),
            Stage::Looking { .. } | Stage::Said(_) => None,
        }
    }
}

/// Why it is still there, or not known to be gone.
#[derive(Clone, Debug)]
pub enum NotDropped {
    /// There was no connection to ask over.
    NotConnected(SharedString),
    Collection(CollectionDropError),
}

impl NotDropped {
    pub fn text(&self) -> SharedString {
        match self {
            Self::NotConnected(why) => why.clone(),
            Self::Collection(error) => error.to_string().into(),
        }
    }

    /// The server has no such collection.
    pub fn is_gone(&self) -> bool {
        matches!(self, Self::Collection(CollectionDropError::Gone(_)))
    }
}

async fn look(
    this: &WeakEntity<DropCollectionDialog>,
    connecting: Connecting,
    asked: AskedCollection,
    cx: &mut AsyncWindowContext,
) -> Result<(DocumentsHandle, Arc<CollectionDropPlan>), NotDropped> {
    let stopped = || NotDropped::NotConnected(t!("connection.engine_stopped").into());
    let documents = connecting.await.map_err(NotDropped::NotConnected)?;
    let handle = documents.clone();
    let looking = this.update(cx, |_, cx| {
        let bridge = cx.global::<EngineBridge>();
        bridge.spawn(async move { handle.prepare_drop_collection(asked).await })
    });
    let looking = looking.map_err(|_| stopped())?;
    let plan = looking.await.map_err(|_| stopped())?;
    Ok((documents, plan.map_err(NotDropped::Collection)?))
}

/// `about 1,000,000, 110 MB`, `none`; nothing when the server does not show it to this user.
fn sizes_said(sizes: &CollectionSizes) -> [(SharedString, SharedString); 2] {
    let documents = match sizes.documents {
        Some(0) => t!("collections.none").into(),
        Some(documents) => t!(
            "collections.about",
            documents = count(documents as usize),
            size = size(sizes.data)
        )
        .into(),
        None => size(sizes.data).into(),
    };
    let indexes = format!("{}, {}", sizes.of_each_index.len(), size(sizes.indexes));
    [
        (t!("collections.documents").into(), documents),
        (t!("collections.indexes").into(), indexes.into()),
    ]
}

/// `a`, `a and b`, `a, b, c, d, e and 7 more`.
fn names(names: &[String]) -> String {
    let (said, more) = match names.len() > NAMED + 1 {
        true => (&names[..NAMED], names.len() - NAMED),
        false => (names, 0),
    };
    let mut said: Vec<String> = said.to_vec();
    if more > 0 {
        said.push(t!("collections.more", count = count(more)).into());
    }
    match said.pop() {
        Some(last) if said.is_empty() => last,
        Some(last) => t!("collections.and", first = said.join(", "), last = last).into(),
        None => String::new(),
    }
}

/// What becomes of the views that read it, which the server does not say.
fn of_views(views: &ViewsOn, name: &str) -> Vec<String> {
    let emptied = match views.emptied.as_slice() {
        [] => None,
        [view] => Some(t!("collections.view_emptied", view = view)),
        more => Some(t!("collections.views_emptied", views = names(more))),
    };
    let reading = match views.reading.as_slice() {
        [] => None,
        [view] => Some(t!("collections.view_reading", view = view, name = name)),
        more => Some(t!(
            "collections.views_reading",
            views = names(more),
            name = name
        )),
    };
    let said = emptied.into_iter().chain(reading);
    said.map(Into::into).collect()
}

impl Render for DropCollectionDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let CollectionName {
            database,
            collection,
        } = &self.ask.name;
        let (title, width) = match self.is_view() {
            true => (
                t!(
                    "collections.drop_this_view",
                    name = collection,
                    database = database
                ),
                VIEW_WIDTH,
            ),
            false => (
                t!(
                    "collections.drop_this",
                    name = collection,
                    database = database
                ),
                WIDTH,
            ),
        };
        let title: SharedString = title.into();
        let badge = self.ask.production.as_ref().map(|environment| {
            let Environment { label, color, .. } = environment;
            (label.clone().into(), environments::badge(label, *color, cx))
        });
        let place = t!("bulk.place", place = self.ask.saved.name);
        dialog::panel("drop-collection-dialog", width, cx)
            .max_h(dialog::max_height(window, cx))
            .key_context(dialog::CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Confirm, _, cx| this.confirm(cx)))
            .on_action(
                cx.listener(|_, _: &Dismiss, _, cx| cx.emit(DropCollectionDialogEvent::Closed)),
            )
            .test_support()
            .aria_label(title.clone())
            .child(
                dialog::title(IconName::Trash, Some(tokens(cx).err), title.clone())
                    .id("drop-collection-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(dialog::explanation_with(
                "drop-collection-place",
                &place,
                badge,
                cx,
            ))
            .child(self.body(cx))
            .child(self.footer(cx))
            .focus_trap("drop-collection-dialog", &self.focus)
    }
}

impl DropCollectionDialog {
    fn body(&self, cx: &mut Context<Self>) -> Div {
        let mut read = v_flex().gap(px(10.));
        match &self.stage {
            Stage::Looking { .. } => {
                read = read.child(waiting(t!("collections.looking").into(), cx));
            }
            Stage::Said(why) => {
                let id = "drop-collection-error";
                read = read.child(ui::message::plain(id, Tone::Err, why.clone(), cx));
            }
            Stage::Review { plan, .. } => read = read.children(self.reviewed(plan, cx)),
            Stage::Dropping { plan } => {
                let name = &self.ask.name.collection;
                let text = t!("collections.dropping", name = name).into();
                read = read
                    .children(self.reviewed(plan, cx))
                    .child(waiting(text, cx));
            }
        }
        // Also before the server answered: the field keeps the focus.
        let name = self.name_field();
        let name = name.filter(|_| !matches!(self.stage, Stage::Said(_)));
        let name = name.map(|field| {
            let label = t!("bulk.type_name", name = self.ask.name.collection);
            h_flex()
                .flex_none()
                .gap(px(10.))
                .child(dialog::marked("drop-collection-type-name", &label, cx))
                .child(
                    ui::input::input(field, "drop-collection-name", Size::Regular)
                        .font_family(theme::code_font(cx))
                        .disabled(matches!(self.stage, Stage::Dropping { .. }))
                        .flex_1(),
                )
        });
        dialog::body()
            .min_h_0()
            .child(dialog::scrolling(
                "drop-collection-body",
                &self.scroll,
                read,
            ))
            .children(name)
    }

    /// What the user reads before agreeing.
    fn reviewed(&self, plan: &CollectionDropPlan, cx: &App) -> Vec<AnyElement> {
        let CollectionName {
            database,
            collection,
        } = &self.ask.name;
        let mut facts = Vec::new();
        facts.extend(plan.sizes().into_iter().flat_map(sizes_said));
        let views = plan.views();
        let on_it = views.map(|views| [&views.emptied[..], &views.reading[..]].concat());
        if let Some(on_it) = on_it.filter(|on_it| !on_it.is_empty()) {
            facts.push((t!("collections.views").into(), names(&on_it).into()));
        }
        let facts = (!facts.is_empty()).then(|| dialog::facts("drop-collection-facts", facts, cx));
        let command: SharedString = plan.command().to_owned().into();
        let command = dialog::whole_commands("drop-collection-command", command, cx);

        let warned = |id, text: String| ui::message::plain(id, Tone::Warn, text.into(), cx);
        let empty = plan.sizes().and_then(|sizes| sizes.documents) == Some(0);
        let mut lost: Vec<String> = Vec::new();
        if !plan.is_view() && !empty {
            lost.push(t!("collections.loses").into());
        }
        lost.extend(
            views
                .into_iter()
                .flat_map(|views| of_views(views, collection)),
        );
        let lost = (!lost.is_empty()).then(|| warned("drop-collection-lost", lost.join(" ")));
        let kept = match plan.kind() {
            CollectionKind::View { on: Some(on) } if !plan.is_on_nothing() => {
                Some(t!("collections.view_on", on = on))
            }
            CollectionKind::View { .. } => Some(t!("collections.view")),
            _ => None,
        };
        let kept = kept.map(|text| {
            let id = "drop-collection-kept";
            ui::message::plain(id, Tone::Info, text.into(), cx)
        });
        let building: Vec<String> = plan.building().iter().map(|it| it.name.clone()).collect();
        let building = match building.as_slice() {
            [] => None,
            [index] => Some(t!("collections.building_one", index = index)),
            more => Some(t!("collections.building", indexes = names(more))),
        };
        let building = building.map(|text| warned("drop-collection-building", text.into()));
        let unsaved = match self.ask.unsaved {
            0 => None,
            1 => Some(t!("collections.unsaved_one", tab = collection)),
            more => Some(t!(
                "collections.unsaved",
                tab = collection,
                documents = count(more)
            )),
        };
        let unsaved = unsaved.map(|text| warned("drop-collection-unsaved", text.into()));
        let database = plan.takes_the_database().then(|| {
            let text = t!("collections.database", database = database);
            warned("drop-collection-database", text.into())
        });
        let said = [lost, kept, building, unsaved, database];
        let said = said.into_iter().flatten();
        facts.into_iter().chain([command]).chain(said).collect()
    }

    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let button = |id, icon, label: std::borrow::Cow<'static, str>, look| {
            ui::button::button(id, icon, label, look, cx)
        };
        let closes = cx.listener(|_, _: &ClickEvent, _, cx| {
            cx.emit(DropCollectionDialogEvent::Closed);
        });
        let footer = dialog::footer(cx);
        if matches!(self.stage, Stage::Said(_)) {
            let id = "drop-collection-close";
            let close = button(id, None, t!("bulk.close"), Look::Primary).on_click(closes);
            return footer.child(div().flex_1()).child(close);
        }
        let copy = button(
            "drop-collection-copy",
            Some(IconName::Copy),
            t!("result.copy"),
            Look::Plain,
        )
        .on_click(cx.listener(|this, _, _, cx| this.copy(cx)));
        // The dialog can go meanwhile, and the command goes on.
        let cancel = match self.stage {
            Stage::Dropping { .. } => t!("bulk.close"),
            _ => t!("dialog.cancel"),
        };
        let cancel = button("drop-collection-cancel", None, cancel, Look::Plain).on_click(closes);
        let label = match (&self.ask.production, self.is_view()) {
            (Some(environment), _) => t!("indexes.drop_in", environment = environment.name),
            (None, true) => t!("collections.drop_view_button"),
            (None, false) => t!("collections.drop_button"),
        };
        let run = button("drop-collection-run", None, label, Look::Danger)
            .on_click(cx.listener(|this, _, _, cx| this.run(cx)));
        let ready = matches!(self.stage, Stage::Review { .. }) && self.is_agreed(cx);
        footer
            .child(ui::button::off(copy, self.plan().is_none()))
            .child(div().flex_1())
            .child(cancel)
            .child(ui::button::off(run, !ready))
    }
}

fn waiting(text: SharedString, cx: &App) -> impl IntoElement + use<> {
    ui::spinner::waiting(text.clone(), cx)
        .id("drop-collection-waiting")
        .test_support()
        .aria_label(text)
}

#[cfg(test)]
mod tests {
    use qd_core::{CollectionSizes, ViewsOn};

    use super::{names, of_views, sizes_said};

    fn list(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_long_list_of_names_is_cut() {
        assert_eq!(names(&list(&["a"])), "a");
        assert_eq!(names(&list(&["a", "b"])), "a and b");
        assert_eq!(
            names(&list(&["a", "b", "c", "d", "e", "f"])),
            "a, b, c, d, e and f",
            "one more takes the place of its name"
        );
        assert_eq!(
            names(&list(&["a", "b", "c", "d", "e", "f", "g"])),
            "a, b, c, d, e and 2 more"
        );
    }

    #[test]
    fn a_view_of_its_documents_is_told_from_one_that_joins_them() {
        let said = |emptied: &[&str], reading: &[&str]| {
            let views = ViewsOn {
                emptied: list(emptied),
                reading: list(reading),
            };
            of_views(&views, "orders").join(" ")
        };
        assert_eq!(said(&[], &[]), "");
        assert_eq!(
            said(&["paid_orders"], &[]),
            "The view paid_orders stays, but will be empty."
        );
        assert_eq!(
            said(&["paid", "open"], &["names"]),
            "The views paid and open stay, but will be empty. The view names stays, without what \
             it reads from orders."
        );
        assert_eq!(
            said(&[], &["a", "b", "c"]),
            "The views a, b and c stay, without what they read from orders."
        );
    }

    #[test]
    fn the_facts_say_how_much_goes() {
        let said = |documents, data| {
            let sizes = CollectionSizes {
                documents,
                average: None,
                data,
                indexes: 4_096,
                of_each_index: vec![("_id_".into(), 4_096)],
            };
            sizes_said(&sizes).map(|(label, value)| format!("{label}: {value}"))
        };
        assert_eq!(
            said(Some(1_000_000), 115_343_360),
            ["Documents: about 1,000,000, 110 MB", "Indexes: 1, 4 KB"]
        );
        assert_eq!(said(Some(0), 0)[0], "Documents: none");
        assert_eq!(said(None, 2_048)[0], "Documents: 2 KB");
    }
}
